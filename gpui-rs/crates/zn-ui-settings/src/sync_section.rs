//! Settings > Sync: the zotero.org account (API key, account name, permissions) and the sync
//! settings saved beside it.
//!
//! Ported from `gpui-ui/src/settings/defs/sync-org.tsx` (`AccountControl`, `PushControl`,
//! `FilesControl`) and `gpui-ui/src/features/websync/client.ts`. The account itself, the key
//! store and the saved settings live in `zn_ui_state::backend::sync_account`; this file only
//! draws them.

use gpui::prelude::*;
use gpui::{div, px, Context, Div, Entity, IntoElement, ParentElement, Styled};
use zn_ui_state::{key_storage_note, AppState, SyncFilesMode, ZOTERO_KEYS_URL};
use zn_ui_theme::{button, toggle_switch, ButtonVariant, ThemeTokens};

use crate::controls::{segmented, setting_row, setting_row_block, status_badge, BadgeTone};
use crate::sections::SettingMeta;
use crate::view::{SettingsSnapshot, SettingsView};

/// The rows of Settings > Sync this module draws.
pub(crate) const ROW_IDS: [&str; 5] = [
    "sync.account",
    "sync.account.files",
    "sync.account.push",
    "sync.account.auto",
    "sync.account.fulltext",
];

/// Draws one of [`ROW_IDS`]; any other row is left to `view.rs`.
pub(crate) fn render_row(
    view: &SettingsView,
    state: &Entity<AppState>,
    meta: &'static SettingMeta,
    last: bool,
    snap: &SettingsSnapshot,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    match meta.id {
        "sync.account" => account_row(view, state, meta, last, snap, theme, cx),
        "sync.account.files" => files_row(state, meta, last, snap, theme),
        "sync.account.push" => {
            let state = state.clone();
            let checked = snap.zotero_sync.settings.push;
            toggle_row(
                meta,
                last,
                "settings-zotero-push",
                checked,
                theme,
                move |on, cx| {
                    state.update(cx, |s, cx| s.set_zotero_sync_push(on, cx));
                },
            )
        }
        "sync.account.auto" => {
            let state = state.clone();
            let checked = snap.zotero_sync.settings.automatically;
            toggle_row(
                meta,
                last,
                "settings-zotero-auto",
                checked,
                theme,
                move |on, cx| {
                    state.update(cx, |s, cx| s.set_zotero_sync_automatically(on, cx));
                },
            )
        }
        "sync.account.fulltext" => {
            let state = state.clone();
            let checked = snap.zotero_sync.settings.full_text;
            toggle_row(
                meta,
                last,
                "settings-zotero-fulltext",
                checked,
                theme,
                move |on, cx| {
                    state.update(cx, |s, cx| s.set_zotero_sync_full_text(on, cx));
                },
            )
        }
        _ => setting_row(
            meta.label,
            meta.description,
            last,
            div().into_any_element(),
            theme,
        ),
    }
}

fn note_line(text: String, theme: &ThemeTokens) -> Div {
    div()
        .text_size(px(11. * theme.scale))
        .line_height(px(15. * theme.scale))
        .text_color(theme.muted_foreground)
        .child(text)
}

fn error_line(text: String, theme: &ThemeTokens) -> Div {
    div()
        .text_size(px(11.5 * theme.scale))
        .line_height(px(16. * theme.scale))
        .text_color(theme.destructive)
        .child(text)
}

/// The account: who the key belongs to, what it may do, the key field, and the ways to remove
/// the key or switch to another account.
fn account_row(
    view: &SettingsView,
    state: &Entity<AppState>,
    meta: &'static SettingMeta,
    last: bool,
    snap: &SettingsSnapshot,
    theme: &ThemeTokens,
    _cx: &mut Context<SettingsView>,
) -> Div {
    let account = &snap.zotero_sync;
    let key_input = view.zotero_key_input.clone();

    let mut badges = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.));
    if account.key_set {
        badges = badges
            .child(status_badge(
                format!("Signed in \u{b7} {}", account.account_label()),
                BadgeTone::Success,
                theme,
            ))
            .child(
                button(
                    "settings-zotero-remove-key",
                    "Remove key",
                    Some("log-out"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click({
                    let state = state.clone();
                    move |_ev, _window, cx| {
                        state.update(cx, |s, cx| s.remove_zotero_sync_account_key(cx));
                    }
                }),
            );
    } else {
        badges = badges.child(status_badge("Not signed in", BadgeTone::Muted, theme));
    }
    if account.busy {
        badges = badges.child(status_badge(
            "Checking key\u{2026}",
            BadgeTone::Primary,
            theme,
        ));
    }

    let mut col = div().flex().flex_col().gap(px(6.)).w_full().child(badges);
    for note in account.permission_notes() {
        col = col.child(note_line(note, theme));
    }

    // The field never shows a saved key again: it starts empty, and who is linked is named above.
    let connect_label = if account.key_set {
        "Replace key"
    } else {
        "Connect"
    };
    col = col.child(
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .w_full()
            .child(
                div()
                    .flex_1()
                    .min_w(px(160.))
                    .max_w(px(300.))
                    .child(key_input.clone()),
            )
            .child(
                button(
                    "settings-zotero-connect",
                    connect_label,
                    Some("cloud"),
                    ButtonVariant::Primary,
                    28.,
                    theme,
                )
                .on_click({
                    let state = state.clone();
                    let key_input = key_input.clone();
                    move |_ev, _window, cx| {
                        let key = key_input.read(cx).text().trim().to_owned();
                        if key.is_empty() {
                            return;
                        }
                        // The key is a secret: the field is cleared as soon as the key is sent,
                        // so it is not left on screen. A rejected key has to be pasted again.
                        key_input.update(cx, |input, cx| input.set_text("", cx));
                        state.update(cx, |s, cx| s.connect_zotero_sync_account(key, false, cx));
                    }
                }),
            )
            .child(
                button(
                    "settings-zotero-signin",
                    "Sign in via Browser\u{2026}",
                    Some("external-link"),
                    ButtonVariant::Ghost,
                    28.,
                    theme,
                )
                .on_click({
                    let state = state.clone();
                    move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.open_dialog = Some(zn_ui_state::ActiveDialog::ZoteroSignIn);
                            cx.notify();
                        });
                    }
                }),
            ),
    );

    if account.other_account {
        col = col.child(
            button(
                "settings-zotero-switch-account",
                "Switch to this account\u{2026}",
                Some("users"),
                ButtonVariant::Outline,
                26.,
                theme,
            )
            .on_click({
                let state = state.clone();
                move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.switch_zotero_sync_account(cx));
                }
            }),
        );
    }

    if let Some(error) = &account.error {
        col = col.child(error_line(error.clone(), theme));
    }

    col = col.child(note_line(
        format!(
            "Create a key at {ZOTERO_KEYS_URL} with library read/write access and file access."
        ),
        theme,
    ));
    if let Some(note) = key_storage_note() {
        col = col.child(note_line(note.to_owned(), theme));
    }

    setting_row_block(
        meta.label,
        meta.description,
        last,
        col.into_any_element(),
        theme,
    )
}

/// What happens to attachment files: kept here, downloaded as needed, or moved both ways.
fn files_row(
    state: &Entity<AppState>,
    meta: &'static SettingMeta,
    last: bool,
    snap: &SettingsSnapshot,
    theme: &ThemeTokens,
) -> Div {
    let ctrl = segmented(
        "settings-zotero-files",
        snap.zotero_sync.settings.files,
        &[
            (SyncFilesMode::Off, "Off"),
            (SyncFilesMode::Download, "Download only"),
            (SyncFilesMode::Sync, "Download and upload"),
        ],
        theme,
        {
            let state = state.clone();
            move |mode, _window, cx| {
                state.update(cx, |s, cx| s.set_zotero_sync_files(mode, cx));
            }
        },
    )
    .into_any_element();
    setting_row(meta.label, meta.description, last, ctrl, theme)
}

fn toggle_row(
    meta: &'static SettingMeta,
    last: bool,
    id: &'static str,
    checked: bool,
    theme: &ThemeTokens,
    on_toggle: impl Fn(bool, &mut gpui::App) + 'static,
) -> Div {
    let ctrl = toggle_switch(id, checked, theme)
        .on_click(move |_ev, _window, cx| on_toggle(!checked, cx))
        .into_any_element();
    setting_row(meta.label, meta.description, last, ctrl, theme)
}
