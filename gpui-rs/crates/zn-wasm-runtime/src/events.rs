//! Plugin event bus for `zinc:plugin@0.1.0` (`lifecycle.wit`, `reader.wit`, `library.wit`).
//!
//! Turns one event into the ordered list of export calls ([`Delivery`]) that the host runtime
//! performs against the plugin components:
//! - lifecycle hooks with real reasons ([`PluginHook`], [`LifecycleReason`], [`lifecycle_args`]),
//! - `events.on-pref-changed`, `on-timer`, `on-plugin-event`, `on-locale-changed`,
//!   `on-permission-changed`,
//! - `notifier-handler.on-events` batches and `reader-events.on-reader-event`,
//! - the per-plugin timer service of `timers.set-timeout` / `set-interval` / `request-idle`.
//!
//! The bus holds no Wasmtime state: one delivery that traps marks its plugin failed
//! ([`PluginEventBus::record_failure`]) and the other plugins keep their deliveries.
//! Timers are driven by the caller's clock: [`PluginEventBus::tick`] fires what is due and
//! re-arms intervals, and a plugin that is stopped or fails loses every timer.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde_json::{json, Value};

/// Maximum live timers per plugin (`lifecycle.wit` `timers`).
pub const MAX_TIMERS_PER_PLUGIN: usize = 64;
/// An interval is never shorter than this (`lifecycle.wit` `timers`).
pub const MIN_INTERVAL_MS: u32 = 10;
/// While every window is hidden or minimized, a timer shorter than 1 s runs at most once a second.
pub const HIDDEN_WINDOW_MIN_INTERVAL_MS: u32 = 1_000;
/// `request-idle` has no idle signal: it fires after min(deadline, this).
pub const DEFAULT_IDLE_DELAY_MS: u32 = 50;
/// Default Zotero priority of a library batch subscription (lower runs first).
pub const DEFAULT_SUBSCRIPTION_PRIORITY: u32 = 100;

/// A lifecycle hook a plugin implements (`lifecycle.wit` `interface lifecycle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PluginHook {
    Install,
    Startup,
    Shutdown,
    Uninstall,
    MainWindowLoad,
    MainWindowUnload,
}

impl PluginHook {
    /// The exported function name: the hook names are the WIT function names.
    pub fn export_name(self) -> &'static str {
        match self {
            PluginHook::Install => "install",
            PluginHook::Startup => "startup",
            PluginHook::Shutdown => "shutdown",
            PluginHook::Uninstall => "uninstall",
            PluginHook::MainWindowLoad => "main-window-load",
            PluginHook::MainWindowUnload => "main-window-unload",
        }
    }

    /// The `lifecycle.hook` case name (`events.on-plugin-event`).
    pub fn as_wit(self) -> &'static str {
        self.export_name()
    }
}

/// Why a lifecycle hook runs (`lifecycle.wit` `enum reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleReason {
    AppStartup,
    AppShutdown,
    AddonEnable,
    AddonDisable,
    AddonInstall,
    AddonUninstall,
    AddonUpgrade,
    AddonDowngrade,
    MainWindowLoad,
    MainWindowUnload,
}

impl LifecycleReason {
    pub fn as_wit(self) -> &'static str {
        match self {
            LifecycleReason::AppStartup => "app-startup",
            LifecycleReason::AppShutdown => "app-shutdown",
            LifecycleReason::AddonEnable => "addon-enable",
            LifecycleReason::AddonDisable => "addon-disable",
            LifecycleReason::AddonInstall => "addon-install",
            LifecycleReason::AddonUninstall => "addon-uninstall",
            LifecycleReason::AddonUpgrade => "addon-upgrade",
            LifecycleReason::AddonDowngrade => "addon-downgrade",
            LifecycleReason::MainWindowLoad => "main-window-load",
            LifecycleReason::MainWindowUnload => "main-window-unload",
        }
    }

    pub fn from_wit(reason: &str) -> Option<Self> {
        Some(match reason.trim() {
            "app-startup" => LifecycleReason::AppStartup,
            "app-shutdown" => LifecycleReason::AppShutdown,
            "addon-enable" => LifecycleReason::AddonEnable,
            "addon-disable" => LifecycleReason::AddonDisable,
            "addon-install" => LifecycleReason::AddonInstall,
            "addon-uninstall" => LifecycleReason::AddonUninstall,
            "addon-upgrade" => LifecycleReason::AddonUpgrade,
            "addon-downgrade" => LifecycleReason::AddonDowngrade,
            "main-window-load" => LifecycleReason::MainWindowLoad,
            "main-window-unload" => LifecycleReason::MainWindowUnload,
            _ => return None,
        })
    }

    /// The hooks this reason runs, in order (`lifecycle.wit` doc comments):
    /// `install` before `startup`, `shutdown` before `uninstall`.
    pub fn plan(self) -> &'static [PluginHook] {
        use PluginHook::{Install, MainWindowLoad, MainWindowUnload, Shutdown, Startup, Uninstall};
        match self {
            LifecycleReason::AppStartup => &[Startup],
            LifecycleReason::AppShutdown => &[Shutdown],
            LifecycleReason::AddonEnable => &[Startup],
            LifecycleReason::AddonDisable => &[Shutdown],
            LifecycleReason::AddonInstall => &[Install, Startup],
            LifecycleReason::AddonUpgrade => &[Install, Startup],
            LifecycleReason::AddonDowngrade => &[Install, Startup],
            LifecycleReason::AddonUninstall => &[Shutdown, Uninstall],
            LifecycleReason::MainWindowLoad => &[MainWindowLoad],
            LifecycleReason::MainWindowUnload => &[MainWindowUnload],
        }
    }

    /// True for the reasons that set `plugin-data.previous-version`.
    pub fn carries_previous_version(self) -> bool {
        matches!(
            self,
            LifecycleReason::AddonUpgrade | LifecycleReason::AddonDowngrade
        )
    }
}

/// `timers.timer-kind` (`events.on-timer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimerKind {
    Timeout,
    Interval,
    Idle,
}

impl TimerKind {
    pub fn as_wit(self) -> &'static str {
        match self {
            TimerKind::Timeout => "timeout",
            TimerKind::Interval => "interval",
            TimerKind::Idle => "idle",
        }
    }

    pub fn from_wit(kind: &str) -> Option<Self> {
        Some(match kind.trim() {
            "timeout" => TimerKind::Timeout,
            "interval" => TimerKind::Interval,
            "idle" => TimerKind::Idle,
            _ => return None,
        })
    }
}

/// `prefs.pref-scope`, for an `on-pref-changed` callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrefScope {
    PluginOwn,
    App,
}

impl PrefScope {
    pub fn as_wit(self) -> &'static str {
        match self {
            PrefScope::PluginOwn => "plugin-own",
            PrefScope::App => "app",
        }
    }
}

/// One event the bus delivers to the plugin callbacks.
#[derive(Debug, Clone, PartialEq)]
pub enum PluginEvent {
    /// A `timers` timer fired (`events.on-timer`).
    Timer {
        timer: u32,
        kind: TimerKind,
    },
    /// A plugin pref or a Zinc pref changed. `plugin` is none for Zinc's own prefs.
    PrefChanged {
        plugin: Option<String>,
        name: String,
        value: Option<Value>,
    },
    /// A lifecycle hook ran. Needs `plugins.read` for other plugins (`events.on-plugin-event`).
    PluginHook {
        plugin: String,
        hook: PluginHook,
        reason: LifecycleReason,
    },
    LocaleChanged {
        locale: String,
    },
    PermissionChanged {
        permission: String,
        granted: bool,
    },
    /// A reader event, already shaped as the WIT `reader-event` variant
    /// (`{"tag": ...}` or the plain kind name).
    ReaderEvent {
        kind: String,
        event: Value,
    },
    /// One `notifier-handler.on-events` batch: for the subscription `subscription` only, or
    /// for every subscription that accepts it when none.
    LibraryBatch {
        subscription: Option<u32>,
        batch: Value,
    },
    /// A host event of another extension point (for example `extend.subscribe-events`),
    /// delivered to every subscription of `name`.
    HostEvent {
        name: String,
        payload: Value,
    },
}

impl PluginEvent {
    pub fn pref_changed(
        plugin: Option<&str>,
        name: impl Into<String>,
        value: Option<Value>,
    ) -> Self {
        PluginEvent::PrefChanged {
            plugin: plugin.map(str::to_owned),
            name: name.into(),
            value,
        }
    }

    /// The event name used in dispatch reports.
    pub fn report_name(&self) -> &'static str {
        match self {
            PluginEvent::Timer { .. } => "timer",
            PluginEvent::PrefChanged { .. } => "pref-changed",
            PluginEvent::PluginHook { .. } => "plugin-hook",
            PluginEvent::LocaleChanged { .. } => "locale-changed",
            PluginEvent::PermissionChanged { .. } => "permission-changed",
            PluginEvent::ReaderEvent { .. } => "reader-event",
            PluginEvent::LibraryBatch { .. } => "library-batch",
            PluginEvent::HostEvent { .. } => "host-event",
        }
    }
}

/// One exported callback call: the host runtime runs it against the plugin component.
#[derive(Debug, Clone, PartialEq)]
pub struct Delivery {
    pub plugin: String,
    pub iface: String,
    pub func: String,
    pub args: Vec<Value>,
    /// Lower runs first, then registration order.
    pub priority: u32,
    /// Registration order inside its interface (0 for events sent to every plugin).
    pub subscription: u32,
    /// The event name, for the dispatch report.
    pub event: String,
    /// The timer this delivery fires, so its interval can be un-marked busy after the call.
    pub timer: Option<u32>,
}

impl Delivery {
    /// The exported callback name for a report, for example `events.on-timer`.
    pub fn callback(&self) -> String {
        format!("{}.{}", self.iface, self.func)
    }
}

/// `plugin-data` (`lifecycle.wit`): what every lifecycle hook gets.
pub fn lifecycle_data(plugin: &str, version: &str, previous_version: Option<&str>) -> Value {
    json!({
        "id": plugin,
        "version": version,
        "previousVersion": previous_version,
    })
}

/// The arguments of one lifecycle hook call.
///
/// Window hooks get the plugin data and the window id (`main-window-load` /
/// `main-window-unload`); the other hooks get the plugin data and the reason.
pub fn lifecycle_args(
    hook: PluginHook,
    plugin: &str,
    version: &str,
    previous_version: Option<&str>,
    reason: LifecycleReason,
    window: Option<u32>,
) -> Vec<Value> {
    let data = lifecycle_data(plugin, version, previous_version);
    match hook {
        PluginHook::MainWindowLoad | PluginHook::MainWindowUnload => {
            vec![data, json!(window.unwrap_or(1))]
        }
        _ => vec![data, json!(reason.as_wit())],
    }
}

/// The reason a lifecycle hook call gets, derived from the hook when only the hook is known.
pub fn reason_for_hook(hook: PluginHook) -> LifecycleReason {
    match hook {
        PluginHook::Install => LifecycleReason::AddonInstall,
        PluginHook::Startup => LifecycleReason::AppStartup,
        PluginHook::Shutdown => LifecycleReason::AddonDisable,
        PluginHook::Uninstall => LifecycleReason::AddonUninstall,
        PluginHook::MainWindowLoad => LifecycleReason::MainWindowLoad,
        PluginHook::MainWindowUnload => LifecycleReason::MainWindowUnload,
    }
}

/// Why `timers.set-*` refused to create a timer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerError {
    /// The plugin failed, so it has no timers any more.
    PluginFailed(String),
    /// More than [`MAX_TIMERS_PER_PLUGIN`] live timers.
    LimitExceeded(usize),
}

impl std::fmt::Display for TimerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TimerError::PluginFailed(plugin) => {
                write!(f, "plugin {plugin} was turned off and has no timers")
            }
            TimerError::LimitExceeded(max) => {
                write!(f, "at most {max} timers per plugin")
            }
        }
    }
}

impl std::error::Error for TimerError {}

#[derive(Debug, Clone)]
struct PrefSubscription {
    plugin: String,
    scope: PrefScope,
    key: String,
    prefix: bool,
    seq: u32,
}

#[derive(Debug, Clone)]
struct LibrarySubscription {
    plugin: String,
    types: Vec<String>,
    kinds: Vec<String>,
    priority: u32,
    skip_own: bool,
}

#[derive(Debug, Clone)]
struct ReaderSubscription {
    plugin: String,
    kinds: Vec<String>,
    seq: u32,
}

#[derive(Debug, Clone)]
struct HostSubscription {
    plugin: String,
    name: String,
    seq: u32,
}

#[derive(Debug, Clone)]
struct TimerEntry {
    plugin: String,
    kind: TimerKind,
    ms: u32,
    due_ms: u64,
    busy: bool,
}

/// Process-wide monotonic clock in milliseconds, used by `timers.monotonic-ms` and by the
/// timer pump. Monotonic here means it never goes back; it is not an uptime clock.
pub fn monotonic_now_ms() -> u64 {
    let start = *monotonic_base()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get_or_insert_with(SystemTime::now);
    SystemTime::now()
        .duration_since(start)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn monotonic_base() -> &'static Mutex<Option<SystemTime>> {
    static START: Mutex<Option<SystemTime>> = Mutex::new(None);
    &START
}

/// Wall-clock time in milliseconds since the Unix epoch (`timers.now`).
pub fn wall_clock_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Normalizes an object type or kind of a `notifier` event (camelCase or kebab-case).
fn normalize_wit_enum(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    for (i, ch) in raw.trim().chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 && !out.ends_with('-') {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else if ch == '_' {
            out.push('-');
        } else {
            out.push(ch);
        }
    }
    out
}

/// Tells the app's event pump that there is something new for it: a timer, a queued event, a
/// call that has to wait, or a failure. The pump sleeps until then.
pub use zn_base::wake_signal::WakeSignal as PumpSignal;

/// A queued reader event is addressed to the subscription generations active at publication;
/// other events keep their existing dispatch-time subscription behavior.
#[derive(Debug)]
pub(crate) struct QueuedPluginEvent {
    event: PluginEvent,
    reader_subscriptions: Option<Vec<u32>>,
}

/// The event bus: subscriptions, timers, failures and the queue of pending events.
#[derive(Debug)]
pub struct PluginEventBus {
    /// Running plugins, in start order (broadcast events go to all of them).
    plugins: Vec<String>,
    prefs: BTreeMap<u32, PrefSubscription>,
    /// Plugins that called `plugins.observe-plugins`, with their registration order.
    hook_observers: BTreeMap<String, u32>,
    library: BTreeMap<u32, LibrarySubscription>,
    reader: BTreeMap<u32, ReaderSubscription>,
    host: BTreeMap<u32, HostSubscription>,
    timers: BTreeMap<u32, TimerEntry>,
    /// Shared by all plugins, so that a number belongs to one timer only.
    next_timer: u32,
    next_pref: u32,
    next_library: u32,
    next_reader: u32,
    next_host: u32,
    next_seq: u32,
    pending: VecDeque<QueuedPluginEvent>,
    signal: Arc<PumpSignal>,
    /// Plugin id -> why it failed. A failed plugin gets no more deliveries.
    failures: BTreeMap<String, String>,
    hidden_windows: bool,
    max_timers: usize,
    min_interval_ms: u32,
    idle_delay_ms: u32,
}

impl Default for PluginEventBus {
    fn default() -> Self {
        Self {
            plugins: Vec::new(),
            prefs: BTreeMap::new(),
            hook_observers: BTreeMap::new(),
            library: BTreeMap::new(),
            reader: BTreeMap::new(),
            host: BTreeMap::new(),
            timers: BTreeMap::new(),
            next_timer: 1,
            next_pref: 1,
            next_library: 1,
            next_reader: 1,
            next_host: 1,
            next_seq: 1,
            pending: VecDeque::new(),
            signal: Arc::default(),
            failures: BTreeMap::new(),
            hidden_windows: false,
            max_timers: MAX_TIMERS_PER_PLUGIN,
            min_interval_ms: MIN_INTERVAL_MS,
            idle_delay_ms: DEFAULT_IDLE_DELAY_MS,
        }
    }
}

impl PluginEventBus {
    pub fn new() -> Self {
        Self::default()
    }

    fn seq(&mut self) -> u32 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        seq
    }

    /// Marks a plugin as running, so broadcast events reach it. Idempotent.
    pub fn register_plugin(&mut self, plugin: &str) {
        if !self.plugins.iter().any(|p| p == plugin) {
            self.plugins.push(plugin.to_owned());
        }
        self.failures.remove(plugin);
    }

    /// The plugin stopped: drops its subscriptions and timers so nothing is delivered to it.
    pub fn unregister_plugin(&mut self, plugin: &str) {
        self.plugins.retain(|p| p != plugin);
        self.forget_plugin(plugin);
    }

    fn forget_plugin(&mut self, plugin: &str) {
        self.prefs.retain(|_, s| s.plugin != plugin);
        self.hook_observers.remove(plugin);
        self.library.retain(|_, s| s.plugin != plugin);
        self.reader.retain(|_, s| s.plugin != plugin);
        self.host.retain(|_, s| s.plugin != plugin);
        self.timers.retain(|_, t| t.plugin != plugin);
    }

    pub fn is_registered(&self, plugin: &str) -> bool {
        self.plugins.iter().any(|p| p == plugin)
    }

    pub fn is_failed(&self, plugin: &str) -> bool {
        self.failures.contains_key(plugin)
    }

    pub fn failure(&self, plugin: &str) -> Option<&str> {
        self.failures.get(plugin).map(String::as_str)
    }

    pub fn failures(&self) -> impl Iterator<Item = (&str, &str)> {
        self.failures.iter().map(|(p, m)| (p.as_str(), m.as_str()))
    }

    /// Marks a plugin failed (a trapping export call). Drops its timers and subscriptions and
    /// returns `true` the first time it fails.
    pub fn record_failure(&mut self, plugin: &str, message: &str) -> bool {
        let first = self
            .failures
            .insert(plugin.to_owned(), message.to_owned())
            .is_none();
        self.plugins.retain(|p| p != plugin);
        self.forget_plugin(plugin);
        first
    }

    /// Clears the failure marker and its reason (the plugin was enabled again).
    pub fn clear_failure(&mut self, plugin: &str) {
        self.failures.remove(plugin);
    }

    /// Live timers of a plugin.
    pub fn timer_count(&self, plugin: &str) -> usize {
        self.timers.values().filter(|t| t.plugin == plugin).count()
    }

    pub fn has_timers(&self) -> bool {
        !self.timers.is_empty()
    }

    /// When the next timer is due, in the caller's clock.
    pub fn next_due_ms(&self) -> Option<u64> {
        self.timers.values().map(|t| t.due_ms).min()
    }

    /// The delay a timer actually waits for (`timers-arm`): an idle timer waits at most
    /// [`DEFAULT_IDLE_DELAY_MS`], an interval waits at least [`MIN_INTERVAL_MS`], and while
    /// every window is hidden a timer shorter than a second waits a second.
    pub fn effective_delay_ms(&self, kind: TimerKind, ms: u32) -> u32 {
        let mut delay = match kind {
            TimerKind::Idle => ms.min(self.idle_delay_ms),
            TimerKind::Timeout | TimerKind::Interval => ms,
        };
        if kind == TimerKind::Interval {
            delay = delay.max(self.min_interval_ms);
        }
        if self.hidden_windows && delay < HIDDEN_WINDOW_MIN_INTERVAL_MS {
            delay = HIDDEN_WINDOW_MIN_INTERVAL_MS;
        }
        delay
    }

    /// Sets whether every window is hidden or minimized (throttles short timers).
    pub fn set_windows_hidden(&mut self, hidden: bool) {
        self.hidden_windows = hidden;
    }

    pub fn windows_hidden(&self) -> bool {
        self.hidden_windows
    }

    /// `timers.set-timeout` / `set-interval` / `request-idle`. Returns the timer id.
    pub fn set_timer(
        &mut self,
        plugin: &str,
        kind: TimerKind,
        ms: u32,
        now_ms: u64,
    ) -> Result<u32, TimerError> {
        if self.is_failed(plugin) {
            return Err(TimerError::PluginFailed(plugin.to_owned()));
        }
        if self.timer_count(plugin) >= self.max_timers {
            return Err(TimerError::LimitExceeded(self.max_timers));
        }
        self.register_plugin(plugin);
        // After the numbers start over, one can still belong to an interval.
        while self.timers.contains_key(&self.next_timer) {
            self.next_timer = self.next_timer.wrapping_add(1).max(1);
        }
        let id = self.next_timer;
        self.next_timer = id.wrapping_add(1).max(1);
        let delay = self.effective_delay_ms(kind, ms);
        let delay = u64::from(delay);
        self.timers.insert(
            id,
            TimerEntry {
                plugin: plugin.to_owned(),
                kind,
                ms,
                due_ms: now_ms.saturating_add(delay),
                busy: false,
            },
        );
        self.signal.raise();
        Ok(id)
    }

    /// `timers.clear`: cancels one timer. Returns `true` if it existed.
    pub fn clear_timer(&mut self, plugin: &str, id: u32) -> bool {
        match self.timers.get(&id) {
            Some(t) if t.plugin == plugin => self.timers.remove(&id).is_some(),
            _ => false,
        }
    }

    /// Every timer of a plugin (its `shutdown`, its disable): a stopped plugin has none.
    pub fn clear_timers(&mut self, plugin: &str) -> usize {
        let before = self.timers.len();
        self.timers.retain(|_, t| t.plugin != plugin);
        before - self.timers.len()
    }

    /// Cancels every timer of every plugin (the app quits).
    pub fn clear_all(&mut self) {
        self.timers.clear();
        self.pending.clear();
    }

    /// Fires what is due at `now_ms` and re-arms intervals. The caller marks an interval timer
    /// busy before running its call and calls [`Self::set_timer_busy`] when the call returns.
    pub fn tick(&mut self, now_ms: u64) -> Vec<Delivery> {
        let mut due: Vec<u32> = self
            .timers
            .iter()
            .filter(|(_, t)| t.due_ms <= now_ms)
            .map(|(id, _)| *id)
            .collect();
        due.sort_by_key(|id| {
            self.timers
                .get(id)
                .map(|t| (t.due_ms, *id))
                .unwrap_or((u64::MAX, *id))
        });

        let mut out = Vec::new();
        for id in due {
            let Some(entry) = self.timers.get(&id).cloned() else {
                continue;
            };
            if entry.busy {
                // The last tick is still running in the plugin: skip this one.
                let delay = u64::from(self.effective_delay_ms(entry.kind, entry.ms));
                if let Some(t) = self.timers.get_mut(&id) {
                    t.due_ms = now_ms.saturating_add(delay);
                }
                continue;
            }
            let delay = u64::from(self.effective_delay_ms(entry.kind, entry.ms));
            match self.timers.get_mut(&id) {
                Some(t) if t.kind == TimerKind::Interval => {
                    t.busy = true;
                    t.due_ms = now_ms.saturating_add(delay);
                }
                Some(_) => {
                    self.timers.remove(&id);
                }
                None => continue,
            }
            out.push(Delivery {
                plugin: entry.plugin,
                iface: "events".to_owned(),
                func: "on-timer".to_owned(),
                args: vec![json!(id), json!(entry.kind.as_wit())],
                priority: DEFAULT_SUBSCRIPTION_PRIORITY,
                subscription: id,
                event: "timer".to_owned(),
                timer: Some(id),
            });
        }
        out
    }

    /// Clears the busy mark of an interval timer after its call returned.
    pub fn set_timer_busy(&mut self, plugin: &str, id: u32, busy: bool) {
        if let Some(t) = self.timers.get_mut(&id) {
            if t.plugin == plugin {
                t.busy = busy;
            }
        }
    }

    /// `prefs.observe`: one subscription per key, or per prefix. Returns the subscription id.
    pub fn observe_prefs(
        &mut self,
        plugin: &str,
        scope: PrefScope,
        key: &str,
        prefix: bool,
    ) -> u32 {
        self.register_plugin(plugin);
        let id = self.next_pref;
        self.next_pref = self.next_pref.wrapping_add(1).max(1);
        let seq = self.seq();
        self.prefs.insert(
            id,
            PrefSubscription {
                plugin: plugin.to_owned(),
                scope,
                key: key.to_owned(),
                prefix,
                seq,
            },
        );
        id
    }

    /// `prefs.unobserve`: `true` if the subscription existed.
    pub fn unobserve_prefs(&mut self, plugin: &str, subscription: u32) -> bool {
        match self.prefs.get(&subscription) {
            Some(s) if s.plugin == plugin => self.prefs.remove(&subscription).is_some(),
            _ => false,
        }
    }

    /// `plugins.observe-plugins`: hook events of all plugins. Returns `true` the first time.
    pub fn observe_plugin_hooks(&mut self, plugin: &str) -> bool {
        self.register_plugin(plugin);
        if self.hook_observers.contains_key(plugin) {
            return false;
        }
        let seq = self.seq();
        self.hook_observers.insert(plugin.to_owned(), seq);
        true
    }

    /// `plugins.stop-observing-plugins`: `true` if the plugin was observing.
    pub fn stop_observing_plugin_hooks(&mut self, plugin: &str) -> bool {
        self.hook_observers.remove(plugin).is_some()
    }

    pub fn is_observing_plugin_hooks(&self, plugin: &str) -> bool {
        self.hook_observers.contains_key(plugin)
    }

    /// `notifier.subscribe`: library change batches for this plugin. Returns the id.
    #[allow(clippy::too_many_arguments)]
    pub fn subscribe_library(
        &mut self,
        plugin: &str,
        types: Vec<String>,
        kinds: Vec<String>,
        priority: u32,
        skip_own: bool,
    ) -> u32 {
        self.register_plugin(plugin);
        let id = self.next_library;
        self.next_library = self.next_library.wrapping_add(1).max(1);
        self.library.insert(
            id,
            LibrarySubscription {
                plugin: plugin.to_owned(),
                types,
                kinds,
                priority,
                skip_own,
            },
        );
        id
    }

    pub fn unsubscribe_library(&mut self, plugin: &str, subscription: u32) -> bool {
        match self.library.get(&subscription) {
            Some(s) if s.plugin == plugin => self.library.remove(&subscription).is_some(),
            _ => false,
        }
    }

    /// `reader.subscribe`: replace this plugin's reader event kinds (empty means all).
    pub fn subscribe_reader(&mut self, plugin: &str, kinds: Vec<String>) -> u32 {
        self.register_plugin(plugin);
        self.reader
            .retain(|_, subscription| subscription.plugin != plugin);
        let id = self.next_reader;
        self.next_reader = self.next_reader.wrapping_add(1).max(1);
        let seq = self.seq();
        self.reader.insert(
            id,
            ReaderSubscription {
                plugin: plugin.to_owned(),
                kinds,
                seq,
            },
        );
        id
    }

    pub fn unsubscribe_reader(&mut self, plugin: &str, subscription: u32) -> bool {
        match self.reader.get(&subscription) {
            Some(s) if s.plugin == plugin => self.reader.remove(&subscription).is_some(),
            _ => false,
        }
    }

    /// Revoking reader.read invalidates pending deliveries as well as future subscriptions.
    pub(crate) fn forget_reader_subscription(&mut self, plugin: &str) {
        self.reader.retain(|_, s| s.plugin != plugin);
    }

    /// A queued reader delivery must still belong to the plugin's current subscription.
    pub fn has_reader_subscription(&self, plugin: &str, subscription: u32) -> bool {
        self.reader
            .get(&subscription)
            .is_some_and(|s| s.plugin == plugin)
    }

    /// A host event subscription (`extend.subscribe-events` and its siblings).
    pub fn subscribe_host_event(&mut self, plugin: &str, name: &str) -> u32 {
        self.register_plugin(plugin);
        let id = self.next_host;
        self.next_host = self.next_host.wrapping_add(1).max(1);
        let seq = self.seq();
        self.host.insert(
            id,
            HostSubscription {
                plugin: plugin.to_owned(),
                name: name.to_owned(),
                seq,
            },
        );
        id
    }

    pub fn unsubscribe_host_event(&mut self, plugin: &str, subscription: u32) -> bool {
        match self.host.get(&subscription) {
            Some(s) if s.plugin == plugin => self.host.remove(&subscription).is_some(),
            _ => false,
        }
    }

    /// Number of subscriptions across every interface for a plugin (its stop clears them).
    pub fn subscription_count(&self, plugin: &str) -> usize {
        self.prefs.values().filter(|s| s.plugin == plugin).count()
            + self.library.values().filter(|s| s.plugin == plugin).count()
            + self.reader.values().filter(|s| s.plugin == plugin).count()
            + self.host.values().filter(|s| s.plugin == plugin).count()
            + usize::from(self.hook_observers.contains_key(plugin))
    }

    /// Queues a reader event only if a plugin has subscribed to this kind. No pump wake
    /// (or queued selection text) when nobody has asked to receive it.
    pub fn enqueue_reader_event(&mut self, kind: &str, event: Value) {
        self.enqueue(PluginEvent::ReaderEvent {
            kind: kind.to_owned(),
            event,
        });
    }

    /// Queues an event for the next [`Self::take_queued`] (imports cannot call back into the
    /// guest, so they queue and the pump dispatches).
    pub fn enqueue(&mut self, event: PluginEvent) {
        let reader_subscriptions = if let PluginEvent::ReaderEvent { kind, .. } = &event {
            let normalized = crate::plugin_ui::normalize_reader_event_kind(kind);
            let ids: Vec<u32> = self
                .reader
                .iter()
                .filter(|(_, s)| {
                    s.kinds.is_empty()
                        || s.kinds.iter().any(|k| {
                            k == "*" || crate::plugin_ui::normalize_reader_event_kind(k) == normalized
                        })
                })
                .map(|(id, _)| *id)
                .collect();
            if ids.is_empty() {
                return;
            }
            Some(ids)
        } else {
            None
        };
        self.pending.push_back(QueuedPluginEvent {
            event,
            reader_subscriptions,
        });
        self.signal.raise();
    }

    /// Raised when the pump has something to do.
    pub fn signal(&self) -> Arc<PumpSignal> {
        Arc::clone(&self.signal)
    }

    pub fn set_signal(&mut self, signal: Arc<PumpSignal>) {
        self.signal = signal;
    }

    /// When the pump has to run again without being told, in the caller's clock: at `retry_ms`,
    /// for the next timer, or now for events that are still queued.
    pub fn plan_pump(&self, now_ms: u64, retry_ms: Option<u64>) -> Option<u64> {
        let queued = (!self.pending.is_empty()).then_some(now_ms);
        [self.next_due_ms(), queued, retry_ms]
            .into_iter()
            .flatten()
            .min()
    }

    /// Drain raw events for diagnostics and tests, not plugin delivery.
    pub fn take_queued(&mut self) -> Vec<PluginEvent> {
        self.pending.drain(..).map(|queued| queued.event).collect()
    }

    pub(crate) fn take_queued_for_dispatch(&mut self) -> Vec<QueuedPluginEvent> {
        self.pending.drain(..).collect()
    }

    pub(crate) fn queued_deliveries(&self, queued: &QueuedPluginEvent) -> Vec<Delivery> {
        let mut deliveries = self.deliveries(&queued.event);
        if let Some(ids) = &queued.reader_subscriptions {
            deliveries.retain(|delivery| ids.contains(&delivery.subscription));
        }
        deliveries
    }

    pub fn queued_len(&self) -> usize {
        self.pending.len()
    }

    /// Turns one event into the ordered export calls for it.
    pub fn deliveries(&self, event: &PluginEvent) -> Vec<Delivery> {
        let mut out = Vec::new();
        match event {
            PluginEvent::Timer { timer, kind } => {
                if let Some(t) = self.timers.get(timer) {
                    if !self.is_failed(&t.plugin) {
                        out.push(Delivery {
                            plugin: t.plugin.clone(),
                            iface: "events".to_owned(),
                            func: "on-timer".to_owned(),
                            args: vec![json!(timer), json!(kind.as_wit())],
                            priority: DEFAULT_SUBSCRIPTION_PRIORITY,
                            subscription: *timer,
                            event: "timer".to_owned(),
                            timer: Some(*timer),
                        });
                    }
                }
            }
            PluginEvent::PrefChanged {
                plugin,
                name,
                value,
            } => {
                let scope = if plugin.is_some() {
                    PrefScope::PluginOwn
                } else {
                    PrefScope::App
                };
                let mut subs: Vec<(u32, String, u32)> = self
                    .prefs
                    .iter()
                    .filter(|(_, s)| s.scope == scope)
                    .filter(|(_, s)| {
                        plugin.as_deref() == Some(s.plugin.as_str()) || plugin.is_none()
                    })
                    .filter(|(_, s)| {
                        s.key == *name || (s.prefix && name.starts_with(s.key.as_str()))
                    })
                    .map(|(id, s)| (*id, s.plugin.clone(), s.seq))
                    .collect();
                subs.sort_by_key(|(id, _, seq)| (*seq, *id));
                for (id, sub_plugin, _) in subs {
                    if self.is_failed(&sub_plugin) {
                        continue;
                    }
                    out.push(Delivery {
                        plugin: sub_plugin,
                        iface: "events".to_owned(),
                        func: "on-pref-changed".to_owned(),
                        args: vec![
                            json!(id),
                            json!(scope.as_wit()),
                            json!(name),
                            value.as_ref().cloned().unwrap_or(Value::Null),
                        ],
                        priority: DEFAULT_SUBSCRIPTION_PRIORITY,
                        subscription: id,
                        event: "pref-changed".to_owned(),
                        timer: None,
                    });
                }
            }
            PluginEvent::PluginHook {
                plugin,
                hook,
                reason,
            } => {
                let mut observers: Vec<(u32, String)> = self
                    .hook_observers
                    .iter()
                    .map(|(p, seq)| (*seq, p.clone()))
                    .collect();
                observers.sort();
                for (seq, observer) in observers {
                    if self.is_failed(&observer) {
                        continue;
                    }
                    out.push(Delivery {
                        plugin: observer,
                        iface: "events".to_owned(),
                        func: "on-plugin-event".to_owned(),
                        args: vec![json!(plugin), json!(hook.as_wit()), json!(reason.as_wit())],
                        priority: DEFAULT_SUBSCRIPTION_PRIORITY,
                        subscription: seq,
                        event: "plugin-hook".to_owned(),
                        timer: None,
                    });
                }
            }
            PluginEvent::LocaleChanged { locale } => {
                for plugin in self.plugins.clone() {
                    if self.is_failed(&plugin) {
                        continue;
                    }
                    out.push(Delivery {
                        plugin,
                        iface: "events".to_owned(),
                        func: "on-locale-changed".to_owned(),
                        args: vec![json!(locale)],
                        priority: DEFAULT_SUBSCRIPTION_PRIORITY,
                        subscription: 0,
                        event: "locale-changed".to_owned(),
                        timer: None,
                    });
                }
            }
            PluginEvent::PermissionChanged {
                permission,
                granted,
            } => {
                for plugin in self.plugins.clone() {
                    if self.is_failed(&plugin) {
                        continue;
                    }
                    out.push(Delivery {
                        plugin,
                        iface: "events".to_owned(),
                        func: "on-permission-changed".to_owned(),
                        args: vec![json!(permission), json!(granted)],
                        priority: DEFAULT_SUBSCRIPTION_PRIORITY,
                        subscription: 0,
                        event: "permission-changed".to_owned(),
                        timer: None,
                    });
                }
            }
            PluginEvent::ReaderEvent { kind, event } => {
                let normalized = crate::plugin_ui::normalize_reader_event_kind(kind);
                let mut subs: Vec<(u32, String, u32)> = self
                    .reader
                    .iter()
                    .filter(|(_, s)| {
                        s.kinds.is_empty()
                            || s.kinds.iter().any(|k| {
                                k == "*"
                                    || crate::plugin_ui::normalize_reader_event_kind(k) == normalized
                            })
                    })
                    .map(|(id, s)| (*id, s.plugin.clone(), s.seq))
                    .collect();
                subs.sort_by_key(|(id, _, seq)| (*seq, *id));
                for (id, plugin, _) in subs {
                    if self.is_failed(&plugin) {
                        continue;
                    }
                    out.push(Delivery {
                        plugin,
                        iface: "reader-events".to_owned(),
                        func: "on-reader-event".to_owned(),
                        args: vec![event.clone()],
                        priority: DEFAULT_SUBSCRIPTION_PRIORITY,
                        subscription: id,
                        event: "reader-event".to_owned(),
                        timer: None,
                    });
                }
            }
            PluginEvent::LibraryBatch {
                subscription,
                batch,
            } => {
                // One batch goes to every subscription that accepts it (Zotero's notifier fans
                // a flush out to all observers); `subscription: Some(id)` targets one of them.
                let mut subs: Vec<(u32, &LibrarySubscription)> = self
                    .library
                    .iter()
                    .filter(|(id, _)| subscription.map_or(true, |only| only == **id))
                    .map(|(id, s)| (*id, s))
                    .collect();
                subs.sort_by_key(|(id, s)| (s.priority, *id));
                for (id, sub) in subs {
                    if self.is_failed(&sub.plugin) {
                        continue;
                    }
                    let accepted = match batch.get("events").and_then(Value::as_array) {
                        Some(events) => {
                            events.is_empty()
                                || events.iter().any(|event| {
                                    let object =
                                        event.get("object").and_then(Value::as_str).unwrap_or("");
                                    let kind =
                                        event.get("kind").and_then(Value::as_str).unwrap_or("");
                                    ObjectFilter {
                                        types: &sub.types,
                                        kinds: &sub.kinds,
                                    }
                                    .accepts(object, kind)
                                        && !(sub.skip_own && event_is_from(event, &sub.plugin))
                                })
                        }
                        // A batch without events (a `refresh`-style flush) goes out unfiltered.
                        None => true,
                    };
                    if accepted {
                        out.push(Delivery {
                            plugin: sub.plugin.clone(),
                            iface: "notifier-handler".to_owned(),
                            func: "on-events".to_owned(),
                            args: vec![json!(id), batch.clone()],
                            priority: sub.priority,
                            subscription: id,
                            event: "library-batch".to_owned(),
                            timer: None,
                        });
                    }
                }
            }
            PluginEvent::HostEvent { name, payload } => {
                let mut subs: Vec<(u32, String, u32)> = self
                    .host
                    .iter()
                    .filter(|(_, s)| s.name == *name)
                    .map(|(id, s)| (*id, s.plugin.clone(), s.seq))
                    .collect();
                subs.sort_by_key(|(id, _, seq)| (*seq, *id));
                for (id, plugin, _) in subs {
                    if self.is_failed(&plugin) {
                        continue;
                    }
                    out.push(Delivery {
                        plugin,
                        iface: "extend-handlers".to_owned(),
                        func: "on-event".to_owned(),
                        args: vec![json!(name), payload.clone()],
                        priority: DEFAULT_SUBSCRIPTION_PRIORITY,
                        subscription: id,
                        event: "host-event".to_owned(),
                        timer: None,
                    });
                }
            }
        }
        out.sort_by_key(|d| (d.priority, d.subscription, d.plugin.clone()));
        out
    }
}

/// Object type / kind filter of a `notifier.subscribe` subscription. Empty means all.
struct ObjectFilter<'a> {
    types: &'a [String],
    kinds: &'a [String],
}

impl ObjectFilter<'_> {
    fn accepts(&self, object: &str, kind: &str) -> bool {
        let object = normalize_wit_enum(object);
        let kind = normalize_wit_enum(kind);
        let type_ok = self.types.is_empty()
            || self
                .types
                .iter()
                .any(|t| t == "*" || normalize_wit_enum(t) == object);
        let kind_ok = self.kinds.is_empty()
            || self
                .kinds
                .iter()
                .any(|k| k == "*" || normalize_wit_enum(k) == kind);
        type_ok && kind_ok
    }
}

/// True when a batch event was written by `plugin` (`notifier.origin` `plugin(plugin-id)`, as
/// `{"plugin": id}`, `{"tag": "plugin", "val": id}` or `"plugin:id"`).
fn event_is_from(event: &Value, plugin: &str) -> bool {
    match event.get("origin") {
        Some(Value::String(s)) => s.strip_prefix("plugin:") == Some(plugin),
        Some(Value::Object(o)) => {
            o.get("plugin").and_then(Value::as_str) == Some(plugin)
                || (o.get("tag").and_then(Value::as_str) == Some("plugin")
                    && o.get("val").and_then(Value::as_str) == Some(plugin))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::task::{Context, Waker};

    use super::*;

    fn hook_event(plugin: &str) -> PluginEvent {
        PluginEvent::PluginHook {
            plugin: plugin.to_owned(),
            hook: PluginHook::Startup,
            reason: LifecycleReason::AppStartup,
        }
    }

    fn library_batch(subscription: Option<u32>, object: &str, kind: &str) -> PluginEvent {
        PluginEvent::LibraryBatch {
            subscription,
            batch: json!({
                "seq": 1,
                "at": 0,
                "events": [{ "object": object, "kind": kind, "ids": ["ABCD1234"] }],
            }),
        }
    }

    #[test]
    fn plugin_hook_events_follow_registration_order_and_skip_a_failed_plugin() {
        let mut bus = PluginEventBus::new();
        bus.observe_plugin_hooks("third");
        bus.observe_plugin_hooks("first");
        bus.observe_plugin_hooks("second");
        assert!(!bus.observe_plugin_hooks("first"), "subscription is unique");

        let plugins: Vec<String> = bus
            .deliveries(&hook_event("third"))
            .into_iter()
            .map(|d| d.plugin)
            .collect();
        assert_eq!(plugins, ["third", "first", "second"], "registration order");

        assert!(bus.record_failure("first", "trap"));
        let plugins: Vec<String> = bus
            .deliveries(&hook_event("third"))
            .into_iter()
            .map(|d| d.plugin)
            .collect();
        assert_eq!(plugins, ["third", "second"], "the failed plugin is skipped");
        assert_eq!(bus.subscription_count("first"), 0);
        assert!(!bus.stop_observing_plugin_hooks("first"));
    }

    #[test]
    fn pref_subscriptions_filter_by_key_prefix_and_scope() {
        let mut bus = PluginEventBus::new();
        let exact = bus.observe_prefs("a", PrefScope::PluginOwn, "ui.theme", false);
        let prefix = bus.observe_prefs("a", PrefScope::PluginOwn, "ui.", true);
        bus.observe_prefs("b", PrefScope::PluginOwn, "ui.theme", false);
        bus.observe_prefs("c", PrefScope::App, "sync.", true);

        let own = bus.deliveries(&PluginEvent::pref_changed(
            Some("a"),
            "ui.theme",
            Some(json!("dark")),
        ));
        let subs: Vec<u32> = own.iter().map(|d| d.subscription).collect();
        assert_eq!(
            subs,
            [exact, prefix],
            "exact before prefix; b is another plugin"
        );
        assert_eq!(own[0].args[1], json!("plugin-own"));

        let other = bus.deliveries(&PluginEvent::pref_changed(Some("b"), "ui.theme", None));
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].args[3], Value::Null);

        let app = bus.deliveries(&PluginEvent::pref_changed(
            None,
            "sync.enabled",
            Some(json!(true)),
        ));
        assert_eq!(app.len(), 1);
        assert_eq!(app[0].plugin, "c");
        assert_eq!(app[0].args[0], json!(app[0].subscription));
        assert_eq!(app[0].args[1], json!("app"));
    }

    #[test]
    fn library_batches_filter_by_object_and_kind_and_run_by_priority() {
        let mut bus = PluginEventBus::new();
        let slow = bus.subscribe_library(
            "slow",
            vec!["item".into()],
            vec!["add".into()],
            DEFAULT_SUBSCRIPTION_PRIORITY,
            false,
        );
        let fast = bus.subscribe_library("fast", Vec::new(), Vec::new(), 50, false);

        let item_add = bus.deliveries(&library_batch(None, "item", "add"));
        let plugins: Vec<String> = item_add.iter().map(|d| d.plugin.clone()).collect();
        assert_eq!(plugins, ["fast", "slow"], "lower priority runs first");
        assert_eq!(
            item_add.iter().map(|d| d.subscription).collect::<Vec<_>>(),
            [fast, slow]
        );

        let collection_add = bus.deliveries(&library_batch(None, "collection", "add"));
        let plugins: Vec<String> = collection_add.iter().map(|d| d.plugin.clone()).collect();
        assert_eq!(
            plugins,
            ["fast"],
            "an item subscription ignores collections"
        );

        let item_delete = bus.deliveries(&library_batch(None, "item", "delete"));
        let plugins: Vec<String> = item_delete.iter().map(|d| d.plugin.clone()).collect();
        assert_eq!(plugins, ["fast"], "kinds filter too");
        let mixed_batch = PluginEvent::LibraryBatch {
            subscription: Some(slow),
            batch: json!({
                "events": [
                    { "object": "collection", "kind": "add" },
                    { "object": "item", "kind": "add" }
                ],
            }),
        };
        let mixed_plugins: Vec<String> = bus
            .deliveries(&mixed_batch)
            .iter()
            .map(|d| d.plugin.clone())
            .collect();
        assert_eq!(
            mixed_plugins,
            ["slow"],
            "a matching event anywhere in a batch reaches its subscription"
        );

        let unknown = bus.deliveries(&library_batch(Some(slow + 100), "item", "add"));
        assert!(
            unknown.is_empty(),
            "only the subscribed plugin gets batches"
        );
    }

    #[test]
    fn reader_subscriptions_filter_by_kind_and_accept_camel_case() {
        let mut bus = PluginEventBus::new();
        bus.subscribe_reader("a", vec!["selection-changed".into()]);
        bus.subscribe_reader("b", vec!["selectionChanged".into()]);

        let matched = bus.deliveries(&PluginEvent::ReaderEvent {
            kind: "selectionChanged".into(),
            event: json!({ "tag": "selection-changed", "val": { "reader": "R1" } }),
        });
        assert_eq!(matched.len(), 2, "both spellings subscribe");

        let unmatched = bus.deliveries(&PluginEvent::ReaderEvent {
            kind: "opened".into(),
            event: json!({ "tag": "opened" }),
        });
        assert!(unmatched.is_empty());
    }

    #[test]
    fn queued_reader_text_cannot_reach_a_later_subscription() {
        let mut bus = PluginEventBus::new();
        let event = json!({"tag": "selection-changed", "val": {"reader": "R1", "selection": null}});
        bus.subscribe_reader("original", vec!["selection-changed".into()]);
        bus.subscribe_reader("replaced", vec!["selection-changed".into()]);
        bus.subscribe_reader("revoked", vec!["selection-changed".into()]);
        bus.enqueue_reader_event("selection-changed", event.clone());
        bus.subscribe_reader("new", vec!["selection-changed".into()]);
        bus.subscribe_reader("replaced", vec!["selection-changed".into()]);
        bus.forget_reader_subscription("revoked");
        bus.subscribe_reader("revoked", vec!["selection-changed".into()]);
        let queued = bus.take_queued_for_dispatch();
        assert_eq!(queued.len(), 1);
        let deliveries = bus.queued_deliveries(&queued[0]);
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].plugin, "original");
        assert_eq!(deliveries[0].args, vec![event]);
    }

    #[test]
    fn a_timeout_fires_once_and_an_interval_repeats_until_cleared() {
        let mut bus = PluginEventBus::new();
        let timeout = bus
            .set_timer("a", TimerKind::Timeout, 50, 0)
            .expect("timeout");
        assert_eq!(bus.next_due_ms(), Some(50));
        assert!(bus.tick(49).is_empty());

        let fired = bus.tick(50);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].func, "on-timer");
        assert_eq!(fired[0].args, [json!(timeout), json!("timeout")]);
        assert_eq!(fired[0].timer, Some(timeout));
        assert!(!bus.has_timers(), "a timeout is gone after it fires");
        assert!(bus.tick(500).is_empty());

        let interval = bus
            .set_timer("a", TimerKind::Interval, 50, 1_000)
            .expect("interval");
        assert_eq!(bus.tick(1_050).len(), 1);
        assert_eq!(bus.timer_count("a"), 1);

        // The callback is still running: the tick is skipped and the next one is re-armed.
        assert!(bus.tick(1_100).is_empty());
        bus.set_timer_busy("a", interval, false);
        assert_eq!(bus.tick(1_150).len(), 1);

        assert!(bus.clear_timer("a", interval));
        assert!(!bus.clear_timer("a", interval));
        assert!(bus.tick(9_999).is_empty());
        assert!(!bus.has_timers());
    }

    #[test]
    fn plugins_do_not_take_each_others_timers() {
        let mut bus = PluginEventBus::new();
        let mut set = |plugin| bus.set_timer(plugin, TimerKind::Interval, 50, 0).expect("timer");
        let (a, b) = (set("a"), set("b"));
        assert_ne!(a, b);
        assert_eq!((bus.timer_count("a"), bus.timer_count("b")), (1, 1));

        let fired: Vec<_> = bus.tick(50).into_iter().map(|d| (d.plugin, d.timer)).collect();
        assert_eq!(fired, [("a".to_owned(), Some(a)), ("b".to_owned(), Some(b))]);

        assert!(!bus.clear_timer("b", a), "a plugin cannot cancel the timer of another one");
        bus.clear_timers("a");
        assert_eq!((bus.timer_count("a"), bus.timer_count("b")), (0, 1));
    }

    #[test]
    fn a_timer_number_in_use_is_skipped_when_the_numbers_start_over() {
        let mut bus = PluginEventBus::new();
        let set = |bus: &mut PluginEventBus| {
            bus.set_timer("a", TimerKind::Interval, 50, 0).expect("timer")
        };
        let first = set(&mut bus);
        bus.next_timer = u32::MAX;
        assert_eq!(set(&mut bus), u32::MAX);
        let again = set(&mut bus);
        assert!(again != first && again != 0);
        assert_eq!(bus.timer_count("a"), 3);
    }

    #[test]
    fn timers_stop_at_the_limit_and_intervals_clamp_to_ten_ms() {
        let mut bus = PluginEventBus::new();
        for _ in 0..MAX_TIMERS_PER_PLUGIN {
            bus.set_timer("a", TimerKind::Timeout, 1_000, 0)
                .expect("timer");
        }
        assert_eq!(
            bus.set_timer("a", TimerKind::Timeout, 1_000, 0),
            Err(TimerError::LimitExceeded(MAX_TIMERS_PER_PLUGIN))
        );
        assert!(bus.set_timer("b", TimerKind::Timeout, 1_000, 0).is_ok());

        assert_eq!(
            bus.effective_delay_ms(TimerKind::Interval, 1),
            MIN_INTERVAL_MS
        );
        assert_eq!(bus.effective_delay_ms(TimerKind::Interval, 5_000), 5_000);
        assert_eq!(
            bus.effective_delay_ms(TimerKind::Idle, 10_000),
            DEFAULT_IDLE_DELAY_MS
        );

        let before = bus.timer_count("a");
        assert_eq!(bus.clear_timers("a"), before);
        assert_eq!(bus.timer_count("a"), 0);
    }

    #[test]
    fn hidden_windows_slow_short_timers_to_one_second() {
        let mut bus = PluginEventBus::new();
        assert_eq!(bus.effective_delay_ms(TimerKind::Timeout, 120), 120);
        bus.set_windows_hidden(true);
        assert!(bus.windows_hidden());
        assert_eq!(bus.effective_delay_ms(TimerKind::Timeout, 120), 1_000);
        assert_eq!(bus.effective_delay_ms(TimerKind::Timeout, 2_000), 2_000);
        bus.set_windows_hidden(false);
        assert_eq!(bus.effective_delay_ms(TimerKind::Timeout, 120), 120);
    }

    #[test]
    fn a_failed_plugin_loses_its_timers_and_subscriptions_and_others_keep_going() {
        let mut bus = PluginEventBus::new();
        bus.observe_prefs("a", PrefScope::PluginOwn, "ui.", true);
        bus.observe_plugin_hooks("a");
        bus.observe_plugin_hooks("b");
        bus.set_timer("a", TimerKind::Timeout, 50, 0)
            .expect("timer");

        assert!(bus.record_failure("a", "trapped in events.on-timer"));
        assert!(bus.is_failed("a"));
        assert_eq!(bus.failure("a"), Some("trapped in events.on-timer"));
        assert_eq!(bus.subscription_count("a"), 0, "nothing left behind");
        assert_eq!(bus.timer_count("a"), 0);
        assert!(bus.set_timer("a", TimerKind::Timeout, 50, 0).is_err());

        let hook_plugins: Vec<String> = bus
            .deliveries(&hook_event("b"))
            .into_iter()
            .map(|d| d.plugin)
            .collect();
        assert_eq!(hook_plugins, ["b"], "the other plugin still gets events");
        assert!(bus
            .deliveries(&PluginEvent::pref_changed(Some("a"), "ui.theme", None))
            .is_empty());
    }

    #[test]
    fn whatever_the_pump_has_to_handle_wakes_it() {
        struct Woken(std::sync::atomic::AtomicUsize);
        impl std::task::Wake for Woken {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let woken = Arc::new(Woken(Default::default()));
        let times = || woken.0.load(std::sync::atomic::Ordering::SeqCst);
        let waker = Waker::from(Arc::clone(&woken));
        let mut cx = Context::from_waker(&waker);

        let mut bus = PluginEventBus::new();
        let signal = bus.signal();
        let seen = signal.seen();
        assert!(signal.poll_since(seen, &mut cx).is_pending());
        assert_eq!(bus.plan_pump(0, None), None, "nothing to do, however long it takes");

        bus.set_timer("a", TimerKind::Timeout, 5_000, 0).expect("timer");
        assert_eq!(times(), 1);
        assert!(signal.poll_since(seen, &mut cx).is_ready());
        let seen = signal.seen();
        assert!(
            signal.poll_since(seen, &mut cx).is_pending(),
            "once observed, waits for the next raise"
        );
        assert_eq!(bus.plan_pump(0, None), Some(5_000), "sleeps until the timer is due");
        assert_eq!(bus.plan_pump(0, Some(400)), Some(400));

        bus.enqueue(PluginEvent::LocaleChanged {
            locale: "de".to_owned(),
        });
        assert_eq!(times(), 2);
        assert_eq!(bus.plan_pump(7, None), Some(7), "an event that is left over is handled now");
        assert!(
            signal.poll_since(seen, &mut cx).is_ready(),
            "plan_pump must not clear a raise since `seen`"
        );
    }

    #[test]
    fn a_raise_during_an_in_flight_old_host_pump_is_not_lost() {
        struct Woken(std::sync::atomic::AtomicUsize);
        impl std::task::Wake for Woken {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let woken = Arc::new(Woken(Default::default()));
        let times = || woken.0.load(std::sync::atomic::Ordering::SeqCst);
        let waker = Waker::from(Arc::clone(&woken));
        let mut cx = Context::from_waker(&waker);

        let signal = Arc::new(PumpSignal::default());
        let mut old_host = PluginEventBus::new();
        old_host.set_signal(Arc::clone(&signal));
        let mut new_host = PluginEventBus::new();
        new_host.set_signal(Arc::clone(&signal));

        // Pump captures generation before running work on `old_host`.
        let seen = signal.seen();
        assert!(signal.poll_since(seen, &mut cx).is_pending());

        // Host replacement installs `new_host` with a timer and raises the shared signal.
        new_host
            .set_timer("new.plugin", TimerKind::Timeout, 5_000, 0)
            .expect("timer");
        signal.raise();
        assert!(times() >= 1);

        // An in-flight `old_host.plan_pump()` finishes afterwards and must not wipe the wakeup.
        assert_eq!(old_host.plan_pump(0, None), None);
        assert!(
            signal.poll_since(seen, &mut cx).is_ready(),
            "wakeup raised during old_host pump must wake the pump for new_host"
        );

        let seen = signal.seen();
        assert!(signal.poll_since(seen, &mut cx).is_pending());
    }

    #[test]
    fn queued_events_are_taken_in_order() {
        let mut bus = PluginEventBus::new();
        bus.enqueue(PluginEvent::LocaleChanged {
            locale: "fr".into(),
        });
        bus.enqueue(PluginEvent::PermissionChanged {
            permission: "library.read".into(),
            granted: true,
        });
        assert_eq!(bus.queued_len(), 2);
        let taken = bus.take_queued();
        assert_eq!(
            taken[0],
            PluginEvent::LocaleChanged {
                locale: "fr".into()
            }
        );
        assert_eq!(taken.len(), 2);
        assert_eq!(bus.queued_len(), 0);
    }

    #[test]
    fn lifecycle_reasons_name_their_hooks_in_order() {
        assert_eq!(
            LifecycleReason::AddonUpgrade.plan(),
            [PluginHook::Install, PluginHook::Startup]
        );
        assert_eq!(
            LifecycleReason::AddonUninstall.plan(),
            [PluginHook::Shutdown, PluginHook::Uninstall]
        );
        assert_eq!(LifecycleReason::AppShutdown.plan(), [PluginHook::Shutdown]);
        assert!(LifecycleReason::AddonDowngrade.carries_previous_version());
        assert!(!LifecycleReason::AddonInstall.carries_previous_version());
        assert_eq!(
            LifecycleReason::from_wit("addon-downgrade"),
            Some(LifecycleReason::AddonDowngrade)
        );

        let args = lifecycle_args(
            PluginHook::MainWindowLoad,
            "a.b",
            "1.0.0",
            None,
            LifecycleReason::MainWindowLoad,
            Some(2),
        );
        assert_eq!(
            args[0],
            json!({ "id": "a.b", "version": "1.0.0", "previousVersion": null })
        );
        assert_eq!(args[1], json!(2));

        let args = lifecycle_args(
            PluginHook::Startup,
            "a.b",
            "1.1.0",
            Some("1.0.0"),
            LifecycleReason::AddonUpgrade,
            None,
        );
        assert_eq!(args[1], json!("addon-upgrade"));
        assert_eq!(args[0]["previousVersion"], json!("1.0.0"));
    }
}
