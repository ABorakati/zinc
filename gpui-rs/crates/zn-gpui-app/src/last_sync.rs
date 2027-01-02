//! Changes are sent to zotero.org once nothing has changed for a few seconds. Those made just before quitting would wait
//! for the next start, and be missing on the person's other computers until then. So Zinc closes its windows at once,
//! sends them, and then ends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{App, Entity, QuitMode};
use zn_ui_state::AppState;

use crate::{ZincApp, open_main_window_count};

/// Longest that Zinc goes on without a window. What is not sent by then is sent after the next start.
const LIMIT: Duration = Duration::from_secs(10);
const CHECK_INTERVAL: Duration = Duration::from_millis(50);

/// What quitting needs to know. Without it, Zinc quits at once.
pub struct LastSync {
    state: Entity<AppState>,
    explicit_quit: Arc<AtomicBool>,
    waiting: bool,
    /// The views of the closed windows: they still have work to do when Zinc ends.
    views: Vec<Entity<ZincApp>>,
}

impl gpui::Global for LastSync {}

impl LastSync {
    pub fn new(state: Entity<AppState>, explicit_quit: Arc<AtomicBool>) -> Self {
        Self { state, explicit_quit, waiting: false, views: Vec::new() }
    }
}

/// Zinc has closed its windows and ends soon, so it opens no others.
pub fn is_waiting(cx: &App) -> bool {
    cx.try_global::<LastSync>().is_some_and(|last| last.waiting)
}

/// Tests that drive the real app must not sync by themselves.
pub(crate) fn syncs_by_itself() -> bool {
    std::env::var_os("ZN_AUTOMATION").is_none() && std::env::var("ZN_SYNC").ok().as_deref() != Some("0")
}

/// The person chose Quit. Call it deferred: it uses every main window.
pub fn quit(cx: &mut App) {
    zn_ui_theme::hot_call(|| {
        let windows = cx.windows().into_iter().filter_map(|window| window.downcast::<ZincApp>());
        let windows: Vec<_> = windows.collect();
        for window in &windows {
            let _ = window.update(cx, |view, _, cx| view.flush_pending_edits(cx));
        }
        crate::window_session::prepare_for_quit(cx);
        if !wait(cx) {
            end(cx);
            return;
        }
        crate::window_session::unregister_all_reader_windows(cx);
        for window in windows {
            let view = window.update(cx, |view, window, cx| {
                view.close_edge_cite_windows(cx);
                view.close_integration_dialog_window(cx);
                view.stop_global_hotkey();
                view.stop_tray();
                window.remove_window();
                cx.entity()
            });
            cx.global_mut::<LastSync>().views.extend(view);
        }
    });
}

/// Sends the last changes once the windows are closed, and then ends Zinc. `false` when there is nothing to wait for,
/// and when Zinc waits already: whoever quits a second time does not want to wait.
pub(crate) fn wait(cx: &mut App) -> bool {
    let Some(last) = cx.try_global::<LastSync>() else {
        return false;
    };
    let (state, explicit_quit) = (last.state.clone(), last.explicit_quit.clone());
    if last.waiting || !syncs_by_itself() || !state.read(cx).should_sync_before_quit() {
        return false;
    }
    cx.global_mut::<LastSync>().waiting = true;
    // The last window is about to close, which would end Zinc on Windows and Linux.
    cx.set_quit_mode(QuitMode::Explicit);
    let until = cx.background_executor().now() + LIMIT;
    cx.spawn(async move |cx| {
        let (mut tried, mut noted) = (0, None);
        loop {
            cx.background_executor().timer(CHECK_INTERVAL).await;
            let done = cx.update(|cx| {
                // The person opened Zinc again meanwhile.
                if open_main_window_count(cx) > 0 {
                    explicit_quit.store(false, Ordering::SeqCst);
                    crate::window_session::cancel_quit(cx);
                    cx.set_quit_mode(QuitMode::Default);
                    cx.set_global(LastSync::new(state.clone(), explicit_quit.clone()));
                    state.update(cx, |st, _| st.stays_after_all(noted == Some(true)));
                    return true;
                }
                let in_time = cx.background_executor().now() < until;
                let sends = in_time && state.update(cx, |st, cx| st.sync_before_quit(&mut tried, cx));
                if !sends {
                    end(cx);
                } else if noted.is_none() {
                    noted = Some(state.update(cx, |st, _| st.show_conflicts_at_next_start()));
                }
                !sends
            });
            if done {
                return;
            }
        }
    })
    .detach();
    true
}

fn end(cx: &mut App) {
    zn_ui_theme::telemetry::mark_clean_exit();
    cx.quit();
}
