//! Startup progress window shown when opening a library requires a first-write backup or
//! SQLite schema upgrade, keeping the UI thread responsive from frame 1.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;

use gpui::{
    App, Bounds, Context, FontWeight, Render, SharedString, Task, TitlebarOptions, Window,
    WindowBounds, WindowDecorations, WindowHandle, WindowKind, WindowOptions, div, prelude::*, px,
    relative, size,
};
use zn_ui_state::backend::StartupUpgradeProgress;
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, icon, spinner, with_alpha};

use crate::window_open::{self, Attempt};

pub const UPGRADE_WINDOW_WIDTH: f32 = 460.0;
pub const UPGRADE_WINDOW_HEIGHT: f32 = 220.0;
pub const UPGRADE_WINDOW_TITLE: &str = "Updating Zinc Library";

/// Shared progress state written by the background `"zn-library-upgrade"` thread and read by
/// [`LibraryUpgradeView`] on each GPUI frame.
#[derive(Debug, Clone)]
pub struct UpgradeUiState {
    pub phase: String,
    pub detail: Option<String>,
    pub fraction: Option<f32>,
    pub error: Option<String>,
}

impl Default for UpgradeUiState {
    fn default() -> Self {
        Self {
            phase: zn_ui_theme::tr(zn_i18n::MsgId::AppUpgradePreparing).to_string(),
            detail: None,
            fraction: None,
            error: None,
        }
    }
}

impl UpgradeUiState {
    pub fn apply_progress(&mut self, progress: StartupUpgradeProgress) {
        self.phase = progress.phase;
        self.detail = progress.detail;
        self.fraction = progress.fraction;
    }
}

/// Compact centered progress window displayed while Zinc backs up and updates a library off the
/// UI thread.
pub struct LibraryUpgradeView {
    state: Arc<Mutex<UpgradeUiState>>,
    cancelled: Arc<AtomicBool>,
    opened_at: Instant,
}

impl LibraryUpgradeView {
    pub fn new(state: Arc<Mutex<UpgradeUiState>>, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            state,
            cancelled,
            opened_at: Instant::now(),
        }
    }
}

impl Render for LibraryUpgradeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        let snapshot = self
            .state
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();

        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .justify_between()
            .gap(px(14.))
            .p(px(22.))
            .bg(theme.canvas)
            .text_color(theme.foreground)
            .font_family(theme.font_sans.clone());

        if let Some(error_msg) = snapshot.error {
            let cancelled = Arc::clone(&self.cancelled);
            return root
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(icon("alert-triangle", 20., theme.destructive))
                        .child(
                            div()
                                .font_family(theme.font_title.clone())
                                .text_size(px(16. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::AppUpgradeFailed)),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(with_alpha(theme.destructive, 0.35))
                        .bg(with_alpha(theme.destructive, 0.08))
                        .px(px(12.))
                        .py(px(10.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.foreground)
                        .child(SharedString::from(error_msg)),
                )
                .child(
                    div().w_full().flex().justify_end().child(
                        button(
                            "upgrade-error-close",
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonClose),
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(move |_ev, window, cx| {
                            cancelled.store(true, Ordering::SeqCst);
                            window.on_window_should_close(cx, |_, _| true);
                            window.remove_window();
                            if cfg!(target_os = "macos") {
                                cx.defer(|cx| {
                                    zn_ui_theme::telemetry::mark_clean_exit();
                                    cx.quit();
                                });
                            }
                        }),
                    ),
                );
        }

        let bar_track = div()
            .relative()
            .w_full()
            .h(px(6.))
            .rounded_full()
            .bg(with_alpha(theme.border, 0.85))
            .overflow_hidden();

        let progress_bar = match snapshot.fraction {
            Some(frac) => {
                let pct = frac.clamp(0.02, 1.0);
                bar_track.child(
                    div()
                        .h_full()
                        .w(relative(pct))
                        .rounded_full()
                        .bg(theme.primary),
                )
            }
            None => {
                // Smooth back-and-forth indeterminate indicator driven by the 50 ms poll tick.
                let period = 1.6_f32;
                let phase = (self.opened_at.elapsed().as_secs_f32() % period) / period;
                let tri = if phase < 0.5 {
                    phase * 2.0
                } else {
                    (1.0 - phase) * 2.0
                };
                let bar_width = 0.34_f32;
                let left_frac = tri * (1.0 - bar_width);
                bar_track.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(left_frac))
                        .w(relative(bar_width))
                        .rounded_full()
                        .bg(with_alpha(theme.primary, 0.85)),
                )
            }
        };

        let mut phase_row = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(px(13. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .child(SharedString::from(snapshot.phase)),
            );

        if let Some(frac) = snapshot.fraction {
            let pct_label = format!("{}%", (frac.clamp(0.0, 1.0) * 100.0).round() as u32);
            phase_row = phase_row.child(
                div()
                    .flex_none()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(pct_label)),
            );
        }

        let mut status_block = div().w_full().flex().flex_col().gap(px(7.)).child(phase_row);
        if let Some(detail) = snapshot.detail {
            status_block = status_block.child(
                div()
                    .min_w_0()
                    .w_full()
                    .truncate()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(detail)),
            );
        }
        status_block = status_block.child(progress_bar);

        root.child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(spinner(18., theme.primary))
                .child(
                    div()
                        .font_family(theme.font_title.clone())
                        .text_size(px(16. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::AppUpgradeHeading)),
                ),
        )
        .child(status_block)
        .child(
            div()
                .w_full()
                .flex()
                .items_start()
                .gap(px(8.))
                .pt(px(2.))
                .child(
                    div()
                        .flex_none()
                        .pt(px(1.))
                        .child(icon("shield-check", 14., theme.muted_foreground)),
                )
                .child(
                    div()
                        .flex_1()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(
                            zn_ui_theme::tr(zn_i18n::MsgId::AppUpgradeSafeToClose),
                        ),
                ),
        )
    }
}

/// Opens the centered startup progress window immediately before spawning off-thread backup and
/// schema migration work.
pub fn open_upgrade_window(
    state: Arc<Mutex<UpgradeUiState>>,
    cancelled: Arc<AtomicBool>,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<WindowHandle<LibraryUpgradeView>>, &mut App) + 'static,
) -> Task<()> {
    let bounds = WindowBounds::Windowed(Bounds::centered(
        None,
        size(px(UPGRADE_WINDOW_WIDTH), px(UPGRADE_WINDOW_HEIGHT)),
        cx,
    ));
    let state_view = Arc::clone(&state);
    let cancelled_view = Arc::clone(&cancelled);
    let attempt = Attempt::new(
        WindowOptions {
            window_bounds: Some(bounds),
            titlebar: Some(TitlebarOptions {
                title: Some(zn_ui_theme::tr(zn_i18n::MsgId::AppUpgradeWindowTitle)),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            app_id: Some("org.zinc.app".to_owned()),
            icon: crate::zinc_window_icon(),
            window_min_size: Some(size(px(400.0), px(190.0))),
            window_decorations: Some(WindowDecorations::Server),
            kind: WindowKind::Normal,
            is_minimizable: true,
            is_resizable: false,
            focus: true,
            show: true,
            ..Default::default()
        },
        move |_window, cx| cx.new(|_cx| LibraryUpgradeView::new(state_view, cancelled_view)),
    );
    window_open::open_window(vec![attempt], cx, move |opened, cx| {
        if let Ok(handle) = &opened {
            wire_upgrade_window(handle, &cancelled, cx);
        }
        then(opened, cx);
    })
}

/// Closing the progress window cancels the start.
fn wire_upgrade_window(
    handle: &WindowHandle<LibraryUpgradeView>,
    cancelled: &Arc<AtomicBool>,
    cx: &mut App,
) {
    let cancelled_close = Arc::clone(cancelled);
    let _ = handle.update(cx, |_view, window, cx| {
        window.activate_window();
        cx.activate(true);
        window.on_window_should_close(cx, move |_window, cx| {
            cancelled_close.store(true, Ordering::SeqCst);
            if cfg!(target_os = "macos") {
                cx.defer(|cx| {
                    zn_ui_theme::telemetry::mark_clean_exit();
                    cx.quit();
                });
            }
            true
        });
    });
    let title = zn_i18n::t(zn_i18n::MsgId::AppUpgradeWindowTitle);
    crate::win_native::force_show_and_lift_title(title.as_str(), false);
    crate::win_native::apply_window_icon();
    crate::sync_native_window_theme(cx.global::<ThemeTokens>());
}

/// Programmatically closes the startup progress window without triggering user cancellation.
pub fn close_upgrade_window(handle: WindowHandle<LibraryUpgradeView>, cx: &mut App) {
    let _ = handle.update(cx, |_view, window, cx| {
        window.on_window_should_close(cx, |_, _| true);
        window.remove_window();
    });
}
