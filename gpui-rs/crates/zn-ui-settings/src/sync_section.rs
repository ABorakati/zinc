//! Settings > Sync: the zotero.org account (API key, account name, permissions) and the sync
//! settings saved beside it.
//!
//! Ported from `gpui-ui/src/settings/defs/sync-org.tsx` (`AccountControl`, `PushControl`,
//! `FilesControl`) and `gpui-ui/src/features/websync/client.ts`. The account itself, the key
//! store and the saved settings live in `zn_ui_state::backend::sync_account`; this file only
//! draws them.

use gpui::prelude::*;
use gpui::{div, px, App, Context, Div, Entity, IntoElement, ParentElement, Styled};
use zn_ui_state::{
    key_storage_note, AppState, SyncFileStorage, SyncFilesMode, WebDavCheck, ZOTERO_KEYS_URL,
};
use zn_ui_theme::text_input::ZnTextInput;
use zn_ui_theme::{button, toggle_switch, ButtonVariant, ThemeTokens};

use crate::controls::{segmented, setting_row, setting_row_block, status_badge, BadgeTone};
use crate::sections::SettingMeta;
use crate::view::{SettingsSnapshot, SettingsView};

/// Draws one of the Settings > Sync rows (`sync.account*`, `sync.webdav`); any other row is left to `view.rs`.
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
        "sync.webdav" => file_storage_row(view, state, meta, last, snap, theme, cx),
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

/// Where attachment files are kept, and the WebDAV server when it is one.
fn file_storage_row(
    view: &SettingsView,
    state: &Entity<AppState>,
    meta: &'static SettingMeta,
    last: bool,
    snap: &SettingsSnapshot,
    theme: &ThemeTokens,
    cx: &Context<SettingsView>,
) -> Div {
    let settings = &snap.zotero_sync.settings;
    let choice = segmented(
        "settings-sync-file-storage",
        settings.file_storage,
        &[
            (SyncFileStorage::Zotero, "zotero.org"),
            (SyncFileStorage::WebDav, "WebDAV server"),
        ],
        theme,
        {
            let state = state.clone();
            move |storage, _window, cx| {
                state.update(cx, |s, cx| s.set_zotero_sync_file_storage(storage, cx));
            }
        },
    );
    let mut col = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .child(div().flex().child(choice));
    if settings.file_storage == SyncFileStorage::WebDav {
        col = webdav_server(col, view, state, snap, theme, cx);
    }
    setting_row_block(
        meta.label,
        meta.description,
        last,
        col.into_any_element(),
        theme,
    )
}

/// Shows stars in the empty password field while a password is saved for the address and user name
/// in the fields. The password itself never comes back to the screen.
pub(crate) fn update_password_hint(
    state: &Entity<AppState>,
    address: &Entity<ZnTextInput>,
    user: &Entity<ZnTextInput>,
    password: &Entity<ZnTextInput>,
    cx: &mut App,
) {
    let saved = state
        .read(cx)
        .is_saved_webdav_server(address.read(cx).text(), user.read(cx).text());
    let hint = if saved { "********" } else { "Password" };
    if password.read(cx).placeholder() != hint {
        password.update(cx, |input, cx| input.set_placeholder(hint, cx));
    }
}

fn webdav_server(
    mut col: Div,
    view: &SettingsView,
    state: &Entity<AppState>,
    snap: &SettingsSnapshot,
    theme: &ThemeTokens,
    cx: &Context<SettingsView>,
) -> Div {
    let settings = &snap.zotero_sync.settings;
    let address = view.webdav_address_input.clone();
    let live_address = address.read(cx).text().trim().to_ascii_lowercase();
    let user = view.webdav_user_input.clone();
    let password = view.webdav_password_input.clone();
    col = col.child(address.clone()).child(
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .w_full()
            .child(div().flex_1().min_w(px(120.)).child(user.clone()))
            .child(div().flex_1().min_w(px(120.)).child(password.clone()))
            .child(
                button(
                    "settings-sync-webdav-save",
                    "Save and test",
                    Some("shield-check"),
                    ButtonVariant::Primary,
                    28.,
                    theme,
                )
                .debug_selector(|| "settings-sync-webdav-save".into())
                .on_click({
                    let state = state.clone();
                    move |_ev, _window, cx| {
                        let secret = password.read(cx).text().to_owned();
                        // Like the API key, the password does not stay on screen.
                        password.update(cx, |input, cx| input.set_text("", cx));
                        let address = address.read(cx).text().to_owned();
                        let user = user.read(cx).text().to_owned();
                        state.update(cx, |s, cx| {
                            s.save_webdav_server(&address, &user, &secret, cx);
                        });
                    }
                }),
            ),
    );
    if !settings.webdav_url.is_empty() {
        let state = state.clone();
        let fields = [
            view.webdav_address_input.clone(),
            view.webdav_user_input.clone(),
            view.webdav_password_input.clone(),
        ];
        col = col.child(
            div().flex().child(
                button(
                    "settings-sync-webdav-remove",
                    "Remove server",
                    Some("trash-2"),
                    ButtonVariant::Ghost,
                    26.,
                    theme,
                )
                .debug_selector(|| "settings-sync-webdav-remove".into())
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.remove_webdav_server(cx));
                    if state.read(cx).zotero_sync_account().settings.webdav_url.is_empty() {
                        for field in &fields {
                            field.update(cx, |input, cx| input.set_text("", cx));
                        }
                    }
                }),
            ),
        );
    }
    let badge = |text: &str, tone| div().flex().child(status_badge(text.to_owned(), tone, theme));
    col = match &snap.zotero_sync.webdav_check {
        WebDavCheck::NotChecked if settings.webdav_url.is_empty() => {
            col.child(badge("Not set up", BadgeTone::Muted))
        }
        WebDavCheck::NotChecked => col.child(note_line(
            "Your password is saved. Type a new one only to replace it.".to_owned(),
            theme,
        )),
        WebDavCheck::Checking => col.child(badge("Checking\u{2026}", BadgeTone::Primary)),
        WebDavCheck::Works => col.child(badge("The server works", BadgeTone::Success)),
        WebDavCheck::FolderMissing(folder) => col
            .child(note_line(
                if folder.ends_with("/zotero/zotero/") {
                    format!(
                        "The server works, but the folder {folder} does not exist. Zinc adds /zotero to the address, as Zotero does, so leave it out."
                    )
                } else {
                    format!("The server works, but the folder {folder} does not exist yet.")
                },
                theme,
            ))
            .child(
                div().flex().child(
                    button(
                        "settings-sync-webdav-create",
                        "Create folder",
                        Some("folder-plus"),
                        ButtonVariant::Outline,
                        26.,
                        theme,
                    )
                    .debug_selector(|| "settings-sync-webdav-create".into())
                    .on_click({
                        let state = state.clone();
                        move |_ev, _window, cx| {
                            state.update(cx, |s, cx| s.create_webdav_folder(cx));
                        }
                    }),
                ),
            ),
        WebDavCheck::Failed(message) => {
            col.child(error_line(format!("This did not work: {message}."), theme))
        }
    };
    if live_address.starts_with("http://")
        || settings.webdav_url.trim().to_ascii_lowercase().starts_with("http://")
    {
        col = col.child(note_line(
            "This address starts with http://, so your password and files are sent unencrypted."
                .to_owned(),
            theme,
        ));
    }
    match settings.files {
        SyncFilesMode::Off => col.child(note_line(
            "No files are synced now: Attachment files is set to Off.".to_owned(),
            theme,
        )),
        SyncFilesMode::Download => col.child(note_line(
            "Files you add here are not uploaded: Attachment files is set to Download only."
                .to_owned(),
            theme,
        )),
        SyncFilesMode::Sync => col,
    }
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    #[gpui::test]
    fn a_saved_password_shows_as_stars_only_for_its_server(cx: &mut TestAppContext) {
        const SERVER: &str = "http://127.0.0.1:9/dav";
        cx.update(|cx| {
            // The demo library keeps the password in memory.
            let state = cx.new(|_| AppState::open(None, true).expect("open the demo library"));
            let [address, user, password] =
                ["", "", "Password"].map(|hint| cx.new(|cx| ZnTextInput::new(hint, cx)));
            let mut hint_for = |server: &str, name: &str, cx: &mut App| {
                address.update(cx, |input, cx| input.set_text(server, cx));
                user.update(cx, |input, cx| input.set_text(name, cx));
                update_password_hint(&state, &address, &user, &password, cx);
                let field = password.read(cx);
                assert!(field.text().is_empty(), "the password is never put back");
                field.placeholder().to_owned()
            };
            assert_eq!(hint_for(SERVER, "ada", cx), "Password");
            state.update(cx, |st, cx| st.save_webdav_server(SERVER, "ada", "s3cret", cx));
            assert_eq!(hint_for(SERVER, "ada", cx), "********");
            assert_eq!(hint_for(SERVER, "eve", cx), "Password");
            assert_eq!(hint_for("https://other.invalid", "ada", cx), "Password");
            assert_eq!(hint_for(SERVER, "ada", cx), "********");
        });
    }
}
