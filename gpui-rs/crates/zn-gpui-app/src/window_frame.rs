//! GPUI glue for remembering the main window's position and size. The decisions live in
//! `zn_ui_state::window_frame`; this module only converts GPUI values and wires the callbacks.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, Bounds, DisplayId, Entity, Pixels, Task, Window, WindowBounds, WindowHandle, point, px,
    size,
};
use zn_ui_state::AppState;

use crate::ZincApp;
use zn_ui_state::window_frame::{
    DisplayInfo, LaunchRequest, Placement, Rect, SavedWindowFrame, WindowFrameState, WindowPlan,
    plan_window,
};

/// How long the window must stay still before its frame is written to preferences.
const SAVE_DELAY: Duration = Duration::from_millis(750);

fn to_rect(b: Bounds<Pixels>) -> Rect {
    Rect::new(
        f32::from(b.origin.x),
        f32::from(b.origin.y),
        f32::from(b.size.width),
        f32::from(b.size.height),
    )
}

fn to_bounds(r: Rect) -> Bounds<Pixels> {
    Bounds::new(point(px(r.x), px(r.y)), size(px(r.width), px(r.height)))
}

/// The opening bounds and display for the main window, from the saved frame (if any) and the
/// displays connected now.
pub fn initial_window_bounds(
    saved: Option<&SavedWindowFrame>,
    launch: LaunchRequest,
    cx: &App,
) -> (WindowBounds, Option<DisplayId>, WindowPlan) {
    let displays = cx.displays();
    let infos: Vec<DisplayInfo> = displays
        .iter()
        .map(|d| DisplayInfo {
            uuid: d.uuid().ok().map(|u| u.to_string()),
            bounds: to_rect(d.bounds()),
            visible: to_rect(d.visible_bounds()),
        })
        .collect();
    let primary = cx
        .primary_display()
        .and_then(|p| displays.iter().position(|d| d.id() == p.id()));
    let plan = plan_window(saved, &infos, primary, launch);
    let display_id = plan.display.map(|i| displays[i].id());
    let bounds = match plan.placement {
        Placement::At(r) => to_bounds(r),
        Placement::Centered { width, height } => {
            Bounds::centered(display_id, size(px(width), px(height)), cx)
        }
    };
    let window_bounds = match plan.state {
        WindowFrameState::Windowed => WindowBounds::Windowed(bounds),
        WindowFrameState::Maximized => WindowBounds::Maximized(bounds),
        WindowFrameState::Fullscreen => WindowBounds::Fullscreen(bounds),
    };
    (window_bounds, display_id, plan)
}

/// Whether the platform lets the app place its own window (not on Wayland).
pub fn can_position_windows(cx: &App) -> bool {
    cx.compositor_name() != "Wayland"
}

/// Reads the window's current bounds, state, and display UUID as a [`SavedWindowFrame`].
pub fn capture_frame(window: &Window, cx: &App) -> Option<SavedWindowFrame> {
    let (bounds, frame_state) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (b, WindowFrameState::Windowed),
        WindowBounds::Maximized(b) => (b, WindowFrameState::Maximized),
        WindowBounds::Fullscreen(b) => (b, WindowFrameState::Fullscreen),
    };
    let display = window
        .display(cx)
        .and_then(|d| d.uuid().ok())
        .map(|u| u.to_string());
    SavedWindowFrame::new(to_rect(bounds), frame_state, display)
}

/// Copies the window's current frame into `state`; true when it changed.
pub fn record_frame(state: &Entity<AppState>, window: &Window, cx: &mut App) -> bool {
    let Some(frame) = capture_frame(window, cx) else {
        return false;
    };
    state.update(cx, |st, _| {
        if st.window_frame.as_ref() == Some(&frame) {
            false
        } else {
            st.window_frame = Some(frame);
            true
        }
    })
}

/// Notes how the main window looks now: at the next start `zn-starter` shows a window like it
/// until Zinc has drawn its own.
#[cfg(windows)]
fn remember_for_starter(state: &Entity<AppState>, cx: &App) {
    let Some((frame, maximized)) = crate::win_native::main_window_frame() else {
        return;
    };
    let Some(path) = zn_ui_state::backend::prefs_path() else {
        return;
    };
    let theme = cx.global::<zn_ui_theme::ThemeTokens>();
    let hint = zn_starter::Hint {
        frame,
        maximized,
        dark: theme.dark,
        follows_system: state.read(cx).theme_mode == zn_ui_theme::ThemeMode::System,
        background: crate::hsla_to_rgb24(theme.canvas),
        text: crate::hsla_to_rgb24(theme.muted_foreground),
    };
    if let Err(err) = std::fs::write(path.with_file_name(zn_starter::HINT_FILE), hint.to_string()) {
        log::warn!("zinc-gpui: could not save how the window looks: {err}");
    }
}

#[cfg(not(windows))]
fn remember_for_starter(_state: &Entity<AppState>, _cx: &App) {}

/// Saves the window's frame to preferences when it moves or resizes (after it settles) and when
/// the app quits. Returns the step to run when the window is about to close: a window has one
/// "should close" handler, which the caller owns, so it calls this from there.
pub fn track_window_frame(
    window: &WindowHandle<ZincApp>,
    state: Entity<AppState>,
    cx: &mut App,
) -> Box<dyn Fn(&mut Window, &mut App)> {
    let pending: Rc<RefCell<Option<Task<()>>>> = Rc::default();

    let st_quit = state.clone();
    let st = state.clone();
    let pending_moves = pending.clone();
    let _ = window.update(cx, move |_, window, cx| {
        cx.observe_window_bounds(window, move |_, window, cx| {
            zn_ui_theme::hot_call(|| {
                if !record_frame(&st, window, cx) {
                    return;
                }
                let st = st.clone();
                // Replacing the task drops (cancels) the previous one, so only the last move saves.
                let task = cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(SAVE_DELAY).await;
                    cx.update(|cx| {
                        st.read(cx).save_prefs_now();
                        crate::window_session::on_window_frame_changed(&st, cx);
                    });
                });
                *pending_moves.borrow_mut() = Some(task);
            });
        })
        .detach();
    });

    // Quitting (Ctrl+Q / Cmd+Q) does not ask the window whether it may close: save a pending
    // frame here.
    let pending_quit = pending.clone();
    cx.on_app_quit(move |cx| {
        zn_ui_theme::hot_call(|| {
            if pending_quit.borrow_mut().take().is_some() {
                st_quit.read(cx).save_prefs_now();
            }
            remember_for_starter(&st_quit, cx);
        });
        async {}
    })
    .detach();

    Box::new(move |window, cx| {
        let changed = record_frame(&state, window, cx);
        if pending.borrow_mut().take().is_some() || changed {
            state.read(cx).save_prefs_now();
        }
        remember_for_starter(&state, cx);
    })
}

/// Tracks a secondary library window's position, size, and display in its own `AppState` and
/// updates the saved multi-window session after moves settle, without overwriting the main
/// window's frame in `prefs.json`.
pub fn track_secondary_window_frame(
    window: &WindowHandle<ZincApp>,
    state: Entity<AppState>,
    cx: &mut App,
) {
    let pending: Rc<RefCell<Option<Task<()>>>> = Rc::default();
    let st = state.clone();
    let _ = window.update(cx, move |_, window, cx| {
        cx.observe_window_bounds(window, move |_, window, cx| {
            zn_ui_theme::hot_call(|| {
                if !record_frame(&st, window, cx) {
                    return;
                }
                let st = st.clone();
                let task = cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(SAVE_DELAY).await;
                    cx.update(|cx| crate::window_session::on_window_frame_changed(&st, cx));
                });
                *pending.borrow_mut() = Some(task);
            });
        })
        .detach();
    });
}
