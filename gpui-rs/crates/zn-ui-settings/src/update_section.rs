//! The Updates settings row that installs a downloaded update ("Restart to Update").
//!
//! The row and its click actions live here so the shared settings view only holds a match arm
//! and a short method. The install itself is `zn_updater::update_install` (Windows NSIS
//! installer, Linux AppImage swap, macOS Zinc.app swap).

use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{div, px, Context, Div, Entity, IntoElement, ParentElement, Styled};

use zn_i18n::MsgId;
use zn_updater::updater::UpdateManifest;
use zn_ui_state::{AppState, ToastKind};
use zn_ui_theme::{button, tr, tr_args, ButtonVariant, ThemeTokens};

use crate::controls::{setting_row_block, status_badge, BadgeTone};
use crate::sections::SettingMeta;
#[cfg(not(target_arch = "wasm32"))]
use crate::view::friendly_update_error;
use crate::view::open_directory_in_file_manager;
use crate::SettingsView;

/// "Restart to Update": verify the download again, start the installer (Windows) or the
/// self-replacement (Linux AppImage, macOS Zinc.app), and quit. On failure the download is
/// dropped, Zinc keeps running on the old version, and the reason is returned for the row.
pub fn restart_to_update(
    state: &Entity<AppState>,
    manifest: &UpdateManifest,
    path: PathBuf,
    cx: &mut Context<SettingsView>,
) -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        #[cfg(feature = "velopack")]
        if zn_updater::velopack_update::active_for_current_install() {
            return match zn_updater::update_marker::while_updating(
                zn_updater::velopack_update::wait_exit_then_apply_updates,
            ) {
                Ok(()) => {
                    // `cx.quit()` runs GPUI's `on_app_quit` handlers (flushing pending note edits
                    // in `ItemPaneView` and saving window state) before exiting so Velopack's
                    // updater applies the update silently and relaunches Zinc.
                    zn_ui_theme::telemetry::mark_clean_exit();
                    cx.quit();
                    None
                }
                Err(err) => {
                    let friendly = friendly_update_error(&err.to_string());
                    state.update(cx, |s, cx| {
                        s.toast(
                            tr(MsgId::SettingsUpdateInstallErr),
                            Some(friendly.clone()),
                            ToastKind::Error,
                            cx,
                        );
                    });
                    Some(friendly)
                }
            };
        }

        let outcome = zn_updater::update_install::install_plan(manifest, path)
            .and_then(|plan| {
                zn_updater::update_marker::while_updating(|| {
                    plan.restart_to_update(std::process::id())
                })
            });
        match outcome {
            Ok(()) => {
                zn_ui_theme::telemetry::mark_clean_exit();
                cx.quit();
                None
            }
            Err(err) => {
                let friendly = friendly_update_error(&err.to_string());
                state.update(cx, |s, cx| {
                    s.toast(
                        tr(MsgId::SettingsUpdateInstallErr),
                        Some(friendly.clone()),
                        ToastKind::Error,
                        cx,
                    );
                });
                Some(friendly)
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (state, manifest, path, cx);
        Some(tr(MsgId::SettingsUpdateBrowserUnavailable).to_string())
    }
}

/// The "Downloaded" row of the Updates section: the version, "Restart to Update" (unless this
/// copy installs by hand, with the reason), and "Open Folder".
#[allow(clippy::too_many_arguments)]
pub fn downloaded_row(
    meta: &SettingMeta,
    last: bool,
    version: &str,
    path: &Path,
    manifest: &UpdateManifest,
    manual_reason: Option<&String>,
    install_error: Option<&String>,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let manifest_for_install = manifest.clone();
    let path_for_install = path.to_path_buf();
    let folder = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.to_path_buf());

    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(status_badge(
            tr_args(MsgId::SettingsUpdateDownloadedVersion, &[("version", version)]),
            BadgeTone::Success,
            theme,
        ));
    if manual_reason.is_none() {
        row = row.child(
            button(
                "settings-updates-install",
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsRestartToUpdate),
                Some("rotate-ccw"),
                ButtonVariant::Primary,
                28.,
                theme,
            )
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.install_downloaded_update(
                    manifest_for_install.clone(),
                    path_for_install.clone(),
                    cx,
                );
            })),
        );
    }
    row = row.child(
        button(
            "settings-updates-open-folder",
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsOpenFolder),
            Some("folder-open"),
            ButtonVariant::Outline,
            28.,
            theme,
        )
        .on_click(cx.listener(move |_this, _ev, _window, _cx| {
            let _ = open_directory_in_file_manager(&folder);
        })),
    );

    let mut panel = div().flex().flex_col().gap(px(6.)).w_full().child(row);
    if let Some(err) = install_error {
        panel = panel.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(status_badge(zn_ui_theme::tr(zn_i18n::MsgId::SettingsStatusUpdatePaused).as_ref(), BadgeTone::Warning, theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(err.clone()),
                ),
        );
    }
    if let Some(reason) = manual_reason {
        panel = panel.child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(reason.clone()),
        );
    }
    setting_row_block(
        crate::sections::localized_setting_label(meta).as_ref(),
        crate::sections::localized_setting_description(meta).as_deref(),
        last,
        panel.into_any_element(),
        theme,
    )
}
