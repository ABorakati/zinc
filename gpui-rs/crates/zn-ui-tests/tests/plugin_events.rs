//! Plugin event delivery from the app's side: the timer pump (timeouts fire once, intervals
//! repeat), the failure report that turns a plugin off with a toast, and the quit wiring.
//!
//! Every test opens an isolated throwaway library (`TempLibraryFixture`) and never touches
//! `data/library.sqlite`. No test starts a real plugin component: the bus and the failure
//! report are exercised directly, and a delivery without a live component is a skip, not a
//! crash.

use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext};
use zn_ui_state::{AppState, EventOutcome, PluginEventReport, ToastKind};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_wasm_runtime::{PluginEvent, TimerKind};

struct Rig<'a> {
    cx: &'a mut TestAppContext,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    Rig {
        cx,
        state,
        _fixture: fixture,
        _env: env,
    }
}

impl Rig<'_> {
    fn set_timeout(&mut self, plugin: &str, kind: TimerKind, ms: u32) -> u32 {
        let now = self.now();
        self.cx.update(|cx| {
            self.state
                .read(cx)
                .plugin_event_bus()
                .expect("event bus")
                .lock()
                .expect("bus lock")
                .set_timer(plugin, kind, ms, now)
                .expect("timer")
        })
    }

    fn now(&mut self) -> u64 {
        self.cx.update(|cx| self.state.read(cx).plugin_clock_ms())
    }

    fn pump(&mut self, now_ms: u64) -> usize {
        self.cx.update(|cx| {
            self.state
                .update(cx, |st, cx| st.pump_plugin_events(now_ms, cx))
        })
    }

    fn timer_count(&mut self, plugin: &str) -> usize {
        self.cx.update(|cx| {
            self.state
                .read(cx)
                .plugin_event_bus()
                .expect("event bus")
                .lock()
                .expect("bus lock")
                .timer_count(plugin)
        })
    }

    fn toasts(&mut self) -> Vec<(String, ToastKind)> {
        self.cx.read(|cx| {
            self.state
                .read(cx)
                .toasts
                .iter()
                .map(|t| (t.title.clone(), t.kind))
                .collect()
        })
    }

    fn report(&mut self, report: PluginEventReport) {
        self.cx.update(|cx| {
            self.state
                .update(cx, |st, cx| st.apply_plugin_event_reports(vec![report], cx))
        });
    }

    fn next_due(&mut self) -> Option<u64> {
        self.cx.update(|cx| {
            self.state
                .read(cx)
                .plugin_event_bus()
                .expect("event bus")
                .lock()
                .expect("bus lock")
                .next_due_ms()
        })
    }
}

fn failed_report(plugin: &str, reason: &str) -> PluginEventReport {
    PluginEventReport {
        plugin: plugin.to_owned(),
        iface: "events".to_owned(),
        func: "on-timer".to_owned(),
        event: "timer".to_owned(),
        outcome: EventOutcome::Failed(reason.to_owned()),
    }
}

#[gpui::test]
fn a_timer_fires_once_through_the_pump_and_an_interval_repeats(cx: &mut TestAppContext) {
    let mut r = open(cx, "plugin-events-timer");
    let plugin = "demo.timer";
    let timeout = r.set_timeout(plugin, TimerKind::Timeout, 40);
    assert!(timeout > 0);
    assert_eq!(r.timer_count(plugin), 1);
    let due = r.next_due().expect("a pending timer");

    assert_eq!(r.pump(due - 1), 0, "nothing is due before its time");
    assert_eq!(r.timer_count(plugin), 1);

    assert_eq!(
        r.pump(due),
        1,
        "the timeout is attempted (the plugin has no live component here)"
    );
    assert!(r.toasts().is_empty(), "a skipped call shows no toast");
    assert_eq!(r.timer_count(plugin), 0, "a timeout fires once");

    let interval = r.set_timeout(plugin, TimerKind::Interval, 40);
    let armed_at = r.now();
    assert_eq!(r.pump(armed_at + 40), 1);
    assert_eq!(r.timer_count(plugin), 1, "an interval stays armed");
    assert_eq!(
        r.pump(armed_at + 40),
        0,
        "not due again in the same millisecond"
    );
    assert_eq!(r.pump(armed_at + 80), 1, "and fires again one period later");
    assert!(
        r.cx.update(|cx| {
            r.state
                .read(cx)
                .plugin_event_bus()
                .expect("event bus")
                .lock()
                .expect("bus lock")
                .clear_timer(plugin, interval)
        }),
        "the plugin can clear it"
    );
    assert_eq!(r.timer_count(plugin), 0);
    assert_eq!(r.next_due(), None);
}

#[gpui::test]
fn a_failed_event_report_turns_the_plugin_off_with_a_toast(cx: &mut TestAppContext) {
    let mut r = open(cx, "plugin-events-failure");
    r.report(failed_report(
        "demo.timer",
        "It stopped in events.on-timer: memory access out of bounds",
    ));

    let toasts = r.toasts();
    assert_eq!(toasts.len(), 1, "one toast per failure");
    assert_eq!(toasts[0].1, ToastKind::Error);
    assert!(
        toasts[0].0.contains("demo.timer"),
        "the toast names the plugin: {}",
        toasts[0].0
    );
    let description = r.cx.read(|cx| {
        r.state.read(cx).toasts[0]
            .description
            .clone()
            .unwrap_or_default()
    });
    assert!(
        description.contains("out of bounds"),
        "the toast says why: {description}"
    );

    // A crash no longer stops the app: the state is still usable and another report works.
    r.report(PluginEventReport {
        plugin: "demo.other".to_owned(),
        iface: "events".to_owned(),
        func: "on-plugin-event".to_owned(),
        event: "plugin-hook".to_owned(),
        outcome: EventOutcome::Delivered,
    });
    assert_eq!(r.toasts().len(), 1, "a delivered event shows no toast");
}

#[gpui::test]
fn the_main_window_and_quit_run_the_lifecycle_plan(cx: &mut TestAppContext) {
    let mut r = open(cx, "plugin-events-lifecycle");
    r.cx.update(|cx| r.state.update(cx, |st, cx| st.wire_plugin_lifecycle(cx)));
    assert!(
        r.cx.update(|cx| r.state.read(cx).plugin_lifecycle_wired()),
        "the app quit subscription is kept"
    );

    // Nothing is installed in the fixture, so the hooks have no component to call.
    r.cx.update(|cx| {
        r.state
            .update(cx, |st, _| st.plugin_main_window_loaded(1))
    });
    r.cx.update(|cx| r.state.update(cx, |st, cx| st.plugin_app_shutdown(cx)));
    assert!(
        !r.cx.update(|cx| r.state.read(cx).plugin_lifecycle_wired()),
        "the quit subscription is dropped on shutdown"
    );
    assert!(r.toasts().is_empty(), "no plugin failed, so no toast");

    r.cx.executor().advance_clock(Duration::from_millis(500));
    r.cx.run_until_parked();
    assert_eq!(r.next_due(), None);
}

#[gpui::test]
fn an_event_from_a_plugin_wakes_the_sleeping_pump(cx: &mut TestAppContext) {
    let mut r = open(cx, "plugin-events-wake");
    r.cx.update(|cx| r.state.update(cx, |st, cx| st.wire_plugin_lifecycle(cx)));
    r.cx.run_until_parked();
    for round in 1..=2 {
        let queued = |r: &mut Rig<'_>| {
            let bus = r.cx.update(|cx| r.state.read(cx).plugin_event_bus());
            bus.expect("event bus").lock().expect("bus lock").queued_len()
        };
        let bus = r.cx.update(|cx| r.state.read(cx).plugin_event_bus());
        bus.expect("event bus")
            .lock()
            .expect("bus lock")
            .enqueue(PluginEvent::LocaleChanged {
                locale: "de".to_owned(),
            });
        assert_eq!(queued(&mut r), 1);
        // The clock stands still: the pump does not find the event by looking now and then.
        r.cx.run_until_parked();
        assert_eq!(queued(&mut r), 0, "round {round}");
    }
}

#[gpui::test]
fn plugin_app_shutdown_wakes_and_exits_a_sleeping_pump(cx: &mut TestAppContext) {
    let mut r = open(cx, "plugin-events-shutdown-wake");
    r.cx.update(|cx| r.state.update(cx, |st, cx| st.wire_plugin_lifecycle(cx)));
    // Let the pump complete its initial pass and park waiting on the signal.
    r.cx.run_until_parked();
    assert!(
        r.cx.update(|cx| r.state.read(cx).plugin_lifecycle_wired()),
        "pump is wired and sleeping"
    );

    r.cx.update(|cx| r.state.update(cx, |st, cx| st.plugin_app_shutdown(cx)));
    assert!(!r.cx.update(|cx| r.state.read(cx).plugin_lifecycle_wired()));
    // The clock stays stopped: shutdown's signal raise must wake the pump so it exits.
    r.cx.run_until_parked();

    // An event enqueued after shutdown is left untouched because the pump has exited.
    let bus = r.cx.update(|cx| r.state.read(cx).plugin_event_bus());
    bus.expect("event bus")
        .lock()
        .expect("bus lock")
        .enqueue(PluginEvent::LocaleChanged {
            locale: "de".to_owned(),
        });
    r.cx.run_until_parked();
    let queued = r
        .cx
        .update(|cx| r.state.read(cx).plugin_event_bus())
        .expect("event bus")
        .lock()
        .expect("bus lock")
        .queued_len();
    assert_eq!(
        queued, 1,
        "the pump exited on shutdown and did not drain later events"
    );
}

#[gpui::test]
fn a_permission_change_reaches_the_bus_and_a_disabled_plugin_loses_its_timer(
    cx: &mut TestAppContext,
) {
    let mut r = open(cx, "plugin-events-permission");
    let plugin = "demo.permission";
    let now = r.now();
    r.set_timeout(plugin, TimerKind::Interval, 1_000);

    r.cx.update(|cx| {
        r.state
            .read(cx)
            .notify_plugin_permission_changed("library.read", true)
    });
    // The callback itself runs on the plugin thread; the bus says which plugins it reaches.
    let event = PluginEvent::PermissionChanged {
        permission: "library.read".to_owned(),
        granted: true,
    };
    let reached: Vec<String> = r.cx.update(|cx| {
        r.state
            .read(cx)
            .plugin_event_bus()
            .expect("event bus")
            .lock()
            .expect("bus lock")
            .deliveries(&event)
            .into_iter()
            .map(|delivery| delivery.plugin)
            .collect()
    });
    assert_eq!(
        reached,
        [plugin],
        "the timer registered the plugin on the bus, so the permission change is addressed to it"
    );

    // Disabling a plugin cancels every timer it still had.
    r.cx.update(|cx| {
        r.state
            .read(cx)
            .plugin_event_bus()
            .expect("event bus")
            .lock()
            .expect("bus lock")
            .record_failure(plugin, "It stopped in events.on-timer");
    });
    assert_eq!(r.timer_count(plugin), 0);
    assert_eq!(r.pump(now + 5_000), 0, "a failed plugin has no timers left");
    assert_eq!(r.next_due(), None);
}
