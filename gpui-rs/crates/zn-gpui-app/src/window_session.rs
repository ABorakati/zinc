//! Tracks every open main library (`ZincApp`) window so restarting Zinc brings all of them back
//! (with their tabs, active tab, split, library tab state, and frame), while windows closed on
//! purpose stay closed and can be brought back with "Reopen Closed Tab" (`Ctrl+Shift+T`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{App, Entity, EntityId, Global, Task, Window, WindowHandle, WindowId};
use zn_ui_state::{AppState, ServiceStatus};
use zn_ui_state::backend::{
    SavedSession, SavedWindow, persist_sync_for_tests, record_closed_window, save_saved_session,
    save_saved_session_now,
};
use zn_ui_theme::ThemeTokens;

use crate::{
    SecondaryWindowSetup, ZincApp, open_main_window_count, open_secondary_main_window_with,
    window_frame,
};

/// Delay before writing `open-tabs.json` after rapid search typing or selection moves.
const SAVE_DELAY: Duration = Duration::from_millis(600);

struct TrackedWindow {
    id: u64,
    handle: WindowHandle<ZincApp>,
    state: Entity<AppState>,
    state_id: EntityId,
    reopen_tabs: bool,
    last_fingerprint: u64,
    last_snapshot: SavedWindow,
}

/// Process-wide tracker for all open library windows.
pub struct WindowSession {
    next_id: u64,
    library: String,
    persistence_allowed: bool,
    explicit_quit: Option<Arc<AtomicBool>>,
    quitting: bool,
    /// Number of in-flight startup restore steps; while non-zero we do not overwrite
    /// `open-tabs.json` with a partial set of windows.
    restoring_remaining: usize,
    windows: Vec<TrackedWindow>,
    last_saved: Option<SavedSession>,
    /// Debounced persistence task; replaced on rapid state updates and cancelled on immediate quit/close saves.
    save_task: Option<Task<()>>,
    /// Latest process-wide connector/Word/MCP status from the primary window so secondary windows
    /// reflect the real state of the process instead of showing "Browser & Word unavailable".
    process_service_status: Option<ServiceStatus>,
}

impl Global for WindowSession {}

fn session_mut(cx: &mut App) -> Option<&mut WindowSession> {
    if cx.has_global::<WindowSession>() {
        Some(cx.global_mut::<WindowSession>())
    } else {
        None
    }
}

/// Drops any tracked window whose GPUI handle is no longer open, so closed windows cannot leak
/// `Entity<AppState>` or reappear in `open-tabs.json` after a cancelled quit or macOS Dock reopen.
fn prune_closed_windows(cx: &mut App) {
    let live_ids: Vec<WindowId> = cx.windows().into_iter().map(|w| w.window_id()).collect();
    if let Some(session) = session_mut(cx) {
        session
            .windows
            .retain(|w| live_ids.contains(&w.handle.window_id()));
    }
}

/// Keeps `WindowSession::library` in sync when the user opens or switches libraries after startup
/// (for example after first-run onboarding when `db_path` started empty).
fn sync_active_library(state: &Entity<AppState>, cx: &mut App) -> bool {
    let (is_demo, db_path) = {
        let st = state.read(cx);
        (st.is_demo, st.db_path.clone())
    };
    if is_demo || db_path.is_empty() || db_path == ":memory:" {
        return false;
    }
    let Some(session) = session_mut(cx) else {
        return false;
    };
    if session.library == db_path {
        return false;
    }
    session.library = db_path;
    session.last_saved = None;
    true
}

/// Initializes the session tracker for a library run and hooks app-quit persistence once.
pub fn init(
    library: String,
    persistence_allowed: bool,
    explicit_quit: Option<Arc<AtomicBool>>,
    cx: &mut App,
) {
    let had_global = cx.has_global::<WindowSession>();
    cx.set_global(WindowSession {
        next_id: 1,
        library,
        persistence_allowed,
        explicit_quit,
        quitting: false,
        restoring_remaining: 0,
        windows: Vec::new(),
        last_saved: None,
        save_task: None,
        process_service_status: None,
    });
    if !had_global {
        cx.on_app_quit(|cx| {
            zn_ui_theme::hot_call(|| {
                prepare_for_quit(cx);
            });
            async {}
        })
        .detach();
    }
}

/// Holds a startup restore guard before window 0 finishes opening so `register_window` cannot
/// overwrite `open-tabs.json` before `restore_after_first_picture` runs.
pub fn begin_restore(cx: &mut App) {
    if let Some(session) = session_mut(cx) {
        session.restoring_remaining = session.restoring_remaining.saturating_add(1);
    }
}

/// Shared explicit-quit flag registered by desktop startup, if any.
pub fn explicit_quit_flag(cx: &App) -> Option<Arc<AtomicBool>> {
    cx.try_global::<WindowSession>()
        .and_then(|s| s.explicit_quit.clone())
}

/// Latest process-wide [`ServiceStatus`] published by the primary window, so newly opened
/// secondary windows display accurate connector/Word status from their very first frame.
pub fn current_service_status(cx: &App) -> Option<ServiceStatus> {
    cx.try_global::<WindowSession>()
        .and_then(|s| s.process_service_status.clone())
}

fn mirror_service_status_from_primary(state: &Entity<AppState>, cx: &mut App) {
    let (is_secondary, next_status) = {
        let st = state.read(cx);
        (st.is_secondary_window, st.service_status.clone())
    };
    if is_secondary {
        return;
    }
    let targets: Vec<Entity<AppState>> = {
        let Some(session) = session_mut(cx) else {
            return;
        };
        if session.process_service_status.as_ref() == Some(&next_status) {
            return;
        }
        session.process_service_status = Some(next_status.clone());
        session
            .windows
            .iter()
            .filter(|w| w.state_id != state.entity_id())
            .map(|w| w.state.clone())
            .collect()
    };
    if !targets.is_empty() {
        cx.defer(move |cx| {
            for target in targets {
                target.update(cx, |st, cx| {
                    if st.is_secondary_window && st.service_status != next_status {
                        st.service_status = next_status.clone();
                        cx.notify();
                    }
                });
            }
        });
    }
}

/// Registers an open library window with the session tracker, observes its tabs/state (and for
/// secondary windows, its bounds), and returns its tracking id.
pub fn register_window(
    window: &WindowHandle<ZincApp>,
    state: Entity<AppState>,
    is_secondary: bool,
    cx: &mut App,
) -> u64 {
    if !cx.has_global::<WindowSession>() {
        let (library, allowed) = {
            let st = state.read(cx);
            let ok = !st.is_demo && !st.db_path.is_empty() && st.db_path != ":memory:";
            (st.db_path.clone(), ok)
        };
        init(library, allowed, None, cx);
    }

    let st_init = state.clone();
    let _ = window.update(cx, |_, window, cx| {
        window_frame::record_frame(&st_init, window, cx);
    });
    if is_secondary {
        window_frame::track_secondary_window_frame(window, state.clone(), cx);
    }

    let state_id = state.entity_id();
    let (reopen_tabs, initial_fingerprint, initial_snapshot) = {
        let st = state.read(cx);
        (st.reopen_tabs, st.session_fingerprint(), st.saved_window())
    };
    prune_closed_windows(cx);
    sync_active_library(&state, cx);
    let (win_id, already_observed) = {
        let session = cx.global_mut::<WindowSession>();
        session.quitting = false;
        if let Some(existing) = session.windows.iter_mut().find(|w| w.state_id == state_id) {
            // macOS Dock reopen reuses the existing AppState in a newly created window.
            existing.handle = *window;
            existing.reopen_tabs = reopen_tabs;
            existing.last_fingerprint = initial_fingerprint;
            existing.last_snapshot = initial_snapshot;
            (existing.id, true)
        } else {
            let id = session.next_id;
            session.next_id = session.next_id.saturating_add(1);
            session.windows.push(TrackedWindow {
                id,
                handle: *window,
                state: state.clone(),
                state_id,
                reopen_tabs,
                last_fingerprint: initial_fingerprint,
                last_snapshot: initial_snapshot,
            });
            (id, false)
        }
    };

    if !already_observed {
        cx.observe(&state, move |state, cx| {
            zn_ui_theme::hot_call(|| {
                on_window_state_changed(win_id, &state, cx);
            });
        })
        .detach();
    }

    if is_secondary {
        if let Some(status) = current_service_status(cx) {
            state.update(cx, |st, cx| {
                if st.service_status != status {
                    st.service_status = status;
                    cx.notify();
                }
            });
        }
    } else {
        mirror_service_status_from_primary(&state, cx);
    }

    save_cached_if_changed(cx);
    win_id
}

fn on_window_state_changed(win_id: u64, state: &Entity<AppState>, cx: &mut App) {
    mirror_service_status_from_primary(state, cx);
    let (now_reopen, fp) = {
        let st = state.read(cx);
        (st.reopen_tabs, st.session_fingerprint())
    };
    let library_changed = sync_active_library(state, cx);
    let mut propagate_to: Vec<Entity<AppState>> = Vec::new();
    let should_schedule = {
        let Some(session) = session_mut(cx) else {
            return;
        };
        if session.quitting {
            return;
        }
        let Some(win) = session.windows.iter_mut().find(|w| w.id == win_id) else {
            return;
        };
        let fp_changed = win.last_fingerprint != fp;
        win.last_fingerprint = fp;
        let toggled = win.reopen_tabs != now_reopen;
        win.reopen_tabs = now_reopen;
        if toggled {
            for other in &mut session.windows {
                if other.id != win_id && other.reopen_tabs != now_reopen {
                    other.reopen_tabs = now_reopen;
                    propagate_to.push(other.state.clone());
                }
            }
            if !now_reopen {
                session.last_saved = None;
                session.save_task = None;
            }
        }
        (fp_changed || toggled || library_changed)
            && session.persistence_allowed
            && session.restoring_remaining == 0
            && session.windows.iter().any(|w| w.reopen_tabs)
    };
    if !propagate_to.is_empty() {
        cx.defer(move |cx| {
            for other in propagate_to {
                other.update(cx, |st, cx| st.sync_reopen_tabs_from_sibling(now_reopen, cx));
            }
        });
    }
    if should_schedule {
        schedule_save(cx);
    }
}

fn schedule_save(cx: &mut App) {
    if persist_sync_for_tests() {
        save_fresh_if_changed(cx);
        return;
    }
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(SAVE_DELAY).await;
        cx.update(|cx| {
            if let Some(session) = session_mut(cx) {
                session.save_task = None;
            }
            save_fresh_if_changed(cx);
        });
    });
    if let Some(session) = session_mut(cx) {
        session.save_task = Some(task);
    }
}

/// Called after a window finishes moving or resizing so `open-tabs.json` records its new frame.
pub fn on_window_frame_changed(state: &Entity<AppState>, cx: &mut App) {
    let state_id = state.entity_id();
    let (frame, fp) = {
        let st = state.read(cx);
        (st.window_frame.clone(), st.session_fingerprint())
    };
    let changed = {
        let Some(session) = session_mut(cx) else {
            return;
        };
        if !session.persistence_allowed || session.quitting || session.restoring_remaining > 0 {
            return;
        }
        let Some(win) = session.windows.iter_mut().find(|w| w.state_id == state_id) else {
            return;
        };
        win.last_fingerprint = fp;
        if win.last_snapshot.frame == frame {
            false
        } else {
            win.last_snapshot.frame = frame;
            true
        }
    };
    if changed {
        save_cached_if_changed(cx);
    }
}

fn build_session_from_cache(cx: &App) -> Option<SavedSession> {
    let session = cx.try_global::<WindowSession>()?;
    if !session.persistence_allowed || session.windows.is_empty() {
        return None;
    }
    if !session.windows.iter().any(|w| w.reopen_tabs) {
        return None;
    }
    if session.library.is_empty() || session.library == ":memory:" {
        return None;
    }
    let mut windows = Vec::with_capacity(session.windows.len());
    for tracked in &session.windows {
        let st = tracked.state.read(cx);
        if st.is_demo || st.db_path != session.library {
            continue;
        }
        windows.push(tracked.last_snapshot.clone());
    }
    if windows.is_empty() {
        return None;
    }
    Some(SavedSession {
        library: session.library.clone(),
        windows,
    })
}

fn build_session_fresh(cx: &mut App) -> Option<SavedSession> {
    let should_prune = cx
        .try_global::<WindowSession>()
        .is_some_and(|s| !s.quitting);
    if should_prune {
        prune_closed_windows(cx);
    }
    let pairs: Vec<(u64, Entity<AppState>, String)> = {
        let session = cx.try_global::<WindowSession>()?;
        if !session.persistence_allowed || session.windows.is_empty() {
            return None;
        }
        if !session.windows.iter().any(|w| w.reopen_tabs) {
            return None;
        }
        if session.library.is_empty() || session.library == ":memory:" {
            return None;
        }
        session
            .windows
            .iter()
            .map(|w| (w.id, w.state.clone(), session.library.clone()))
            .collect()
    };
    let mut snapshots: Vec<(u64, u64, SavedWindow)> = Vec::with_capacity(pairs.len());
    for (id, state, library) in pairs {
        let st = state.read(cx);
        if st.is_demo || st.db_path != library {
            continue;
        }
        snapshots.push((id, st.session_fingerprint(), st.saved_window()));
    }
    if snapshots.is_empty() {
        return None;
    }
    let session = cx.global_mut::<WindowSession>();
    let mut windows = Vec::with_capacity(snapshots.len());
    for (id, fp, snap) in snapshots {
        if let Some(tracked) = session.windows.iter_mut().find(|w| w.id == id) {
            tracked.last_fingerprint = fp;
            tracked.last_snapshot = snap.clone();
        }
        windows.push(snap);
    }
    Some(SavedSession {
        library: session.library.clone(),
        windows,
    })
}

fn save_cached_if_changed(cx: &mut App) {
    let can_save = cx.try_global::<WindowSession>().is_some_and(|s| {
        s.persistence_allowed && !s.quitting && s.restoring_remaining == 0
    });
    if !can_save {
        return;
    }
    prune_closed_windows(cx);
    let next = build_session_from_cache(cx);
    let changed = {
        let session = cx.global_mut::<WindowSession>();
        if session.last_saved == next {
            false
        } else {
            session.last_saved = next.clone();
            true
        }
    };
    if changed && let Some(saved) = next {
        save_saved_session(&saved);
    }
}

fn save_fresh_if_changed(cx: &mut App) {
    let can_save = cx.try_global::<WindowSession>().is_some_and(|s| {
        s.persistence_allowed && !s.quitting && s.restoring_remaining == 0
    });
    if !can_save {
        return;
    }
    let next = build_session_fresh(cx);
    let changed = {
        let session = cx.global_mut::<WindowSession>();
        if session.last_saved == next {
            false
        } else {
            session.last_saved = next.clone();
            true
        }
    };
    if changed && let Some(saved) = next {
        save_saved_session(&saved);
    }
}

/// Called from a main library window's `on_window_should_close` handler.
///
/// - When `will_actually_close` is `false` (minimized to tray), the window stays in the session.
/// - When the app is quitting, the full multi-window snapshot is preserved.
/// - When this is the last open library window, closing it counts as quitting: its state and
///   frame are saved and flushed immediately.
/// - When another library window stays open, this window is pushed onto `ClosedWindows` (for
///   `Ctrl+Shift+T`), removed from the session, and `open-tabs.json` is updated with the
///   remaining open windows.
pub fn on_window_closing(
    win_id: u64,
    window: &Window,
    will_actually_close: bool,
    cx: &mut App,
) {
    let state_opt = cx
        .try_global::<WindowSession>()
        .and_then(|s| s.windows.iter().find(|w| w.id == win_id))
        .map(|w| w.state.clone());
    let Some(state) = state_opt else {
        return;
    };
    window_frame::record_frame(&state, window, cx);

    if !will_actually_close {
        on_window_frame_changed(&state, cx);
        return;
    }

    let (is_quitting, is_last, restoring) = {
        let Some(session) = cx.try_global::<WindowSession>() else {
            return;
        };
        let quitting = session.quitting
            || session
                .explicit_quit
                .as_ref()
                .is_some_and(|f| f.load(Ordering::SeqCst))
            || crate::last_sync::is_waiting(cx);
        let last = open_main_window_count(cx) <= 1 || session.windows.len() <= 1;
        (quitting, last, session.restoring_remaining > 0)
    };

    if is_quitting {
        return;
    }

    if is_last {
        let saved = (!restoring).then(|| build_session_fresh(cx)).flatten();
        if let Some(session) = session_mut(cx) {
            session.quitting = true;
            session.save_task = None;
            if let Some(ref s) = saved {
                session.last_saved = Some(s.clone());
            }
        }
        if let Some(saved) = saved {
            save_saved_session_now(&saved);
        }
        return;
    }

    let closed_snapshot = state.read(cx).saved_window();
    record_closed_window(closed_snapshot, cx);
    if let Some(session) = session_mut(cx) {
        session.windows.retain(|w| w.id != win_id);
        session.save_task = None;
    }
    save_fresh_if_changed(cx);
}

/// Snapshots every currently open library window (including its final frame), flushes
/// `open-tabs.json`, and freezes the session so window destruction during shutdown cannot erase
/// any window.
pub fn prepare_for_quit(cx: &mut App) {
    let handles_and_states: Vec<(WindowHandle<ZincApp>, Entity<AppState>)> = {
        let Some(session) = cx.try_global::<WindowSession>() else {
            return;
        };
        if session.quitting {
            return;
        }
        session
            .windows
            .iter()
            .map(|w| (w.handle, w.state.clone()))
            .collect()
    };
    for (handle, state) in handles_and_states {
        let _ = handle.update(cx, |_, window, cx| {
            window_frame::record_frame(&state, window, cx);
        });
    }
    let restoring = cx
        .try_global::<WindowSession>()
        .is_some_and(|s| s.restoring_remaining > 0);
    let saved = (!restoring).then(|| build_session_fresh(cx)).flatten();
    if let Some(session) = session_mut(cx) {
        session.quitting = true;
        session.save_task = None;
        if let Some(ref s) = saved {
            session.last_saved = Some(s.clone());
        }
    }
    if let Some(saved) = saved {
        save_saved_session_now(&saved);
    }
}

/// Removes every tracked window from `OpenReaderPageRegistry` when all windows are removed
/// during `last_sync::quit`.
pub fn unregister_all_reader_windows(cx: &mut App) {
    let states: Vec<Entity<AppState>> = cx
        .try_global::<WindowSession>()
        .map(|s| s.windows.iter().map(|w| w.state.clone()).collect())
        .unwrap_or_default();
    for state in states {
        state.update(cx, |st, cx| st.unregister_reader_window(cx));
    }
}

/// Clears the quitting freeze if a pending quit is cancelled (e.g. user reopens Zinc during
/// pre-quit sync) and drops any already-closed window handles from the session.
pub fn cancel_quit(cx: &mut App) {
    if let Some(session) = session_mut(cx) {
        session.quitting = false;
    }
    prune_closed_windows(cx);
}

/// Restores window 0 into `primary_state` and opens a secondary window for each additional saved
/// window once the first picture has painted. When `guard_already_held` is `true` (via
/// [`begin_restore`]), this consumes that guard once all windows have been restored.
pub fn restore_after_first_picture(
    primary_state: &Entity<AppState>,
    saved_session: Option<SavedSession>,
    after_crash: bool,
    minimize_secondary: bool,
    guard_already_held: bool,
    cx: &mut App,
) {
    let held_initial_guard = saved_session.is_some();
    if held_initial_guard && !guard_already_held {
        begin_restore(cx);
    }
    let state = primary_state.clone();
    cx.spawn(async move |cx| {
        cx.background_executor()
            .spawn(async { zn_ui_state::first_picture::wait() })
            .await;
        cx.update(|cx| {
            restore_saved_session_now(&state, saved_session, after_crash, minimize_secondary, cx);
            if held_initial_guard {
                finish_restoring_one(cx);
            }
        });
    })
    .detach();
}

/// Restores `saved_session` synchronously for window 0 and spawns any saved secondary windows.
pub fn restore_saved_session_now(
    primary_state: &Entity<AppState>,
    saved_session: Option<SavedSession>,
    after_crash: bool,
    minimize_secondary: bool,
    cx: &mut App,
) {
    let Some(saved_session) = saved_session else {
        save_fresh_if_changed(cx);
        return;
    };
    let (reopen_tabs, is_demo, db_path) = {
        let st = primary_state.read(cx);
        (st.reopen_tabs, st.is_demo, st.db_path.clone())
    };
    if !reopen_tabs || is_demo || saved_session.library != db_path {
        return;
    }

    let mut windows = saved_session.windows.into_iter();
    if let Some(first) = windows.next() {
        primary_state.update(cx, |st, cx| {
            st.restore_saved_window(first, after_crash, cx);
        });
    }
    let secondary: Vec<SavedWindow> = windows.collect();
    if secondary.is_empty() {
        save_fresh_if_changed(cx);
        return;
    }

    if let Some(session) = session_mut(cx) {
        session.restoring_remaining = session
            .restoring_remaining
            .saturating_add(secondary.len());
    }
    let theme = cx
        .try_global::<ThemeTokens>()
        .cloned()
        .unwrap_or_else(|| primary_state.read(cx).build_theme_tokens());
    let db_opt = (!db_path.trim().is_empty() && db_path != ":memory:").then_some(db_path);
    for saved_win in secondary {
        let options = SecondaryWindowSetup {
            db_path: db_opt.clone(),
            is_demo: false,
            theme_tokens: theme.clone(),
            saved_frame: saved_win.frame.clone(),
            saved_window: Some(saved_win),
            after_crash,
            focus: false,
            minimize: minimize_secondary,
        };
        match open_secondary_main_window_with(options, cx, move |opened, cx| {
            if let Err(err) = &opened {
                log::warn!("zinc-gpui: could not reopen a saved window: {err:#}");
            }
            finish_restoring_one(cx);
        }) {
            Ok(task) => task.detach(),
            Err(err) => {
                log::warn!("zinc-gpui: could not reopen a saved window: {err:#}");
                finish_restoring_one(cx);
            }
        }
    }
}

fn finish_restoring_one(cx: &mut App) {
    let done = {
        let Some(session) = session_mut(cx) else {
            return;
        };
        session.restoring_remaining = session.restoring_remaining.saturating_sub(1);
        session.restoring_remaining == 0
    };
    if done {
        save_fresh_if_changed(cx);
    }
}

/// Reopens a closed library window at its saved frame with its saved tabs and library tab state.
pub fn reopen_closed_window(
    saved: SavedWindow,
    db_path: Option<String>,
    is_demo: bool,
    theme_tokens: ThemeTokens,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<WindowHandle<ZincApp>>, &mut App) + 'static,
) -> anyhow::Result<Task<()>> {
    let options = SecondaryWindowSetup {
        db_path,
        is_demo,
        theme_tokens,
        saved_frame: saved.frame.clone(),
        saved_window: Some(saved),
        after_crash: false,
        focus: true,
        minimize: false,
    };
    open_secondary_main_window_with(options, cx, then)
}

/// Number of library windows currently tracked in [`WindowSession`].
#[doc(hidden)]
pub fn tracked_window_count(cx: &App) -> usize {
    cx.try_global::<WindowSession>()
        .map_or(0, |s| s.windows.len())
}
