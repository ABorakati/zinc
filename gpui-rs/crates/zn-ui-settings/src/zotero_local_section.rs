//! Settings > Sync: "Sync with Zotero on this computer".
//!
//! Four rows, all drawn from `AppState::zotero_local_view()`:
//! the switch, the Zotero data folder (Find Zotero / Browse / Validate / Use automatic), the opt-in
//! to write changes into Zotero (with the "I have a backup" confirmation), and the status with
//! Sync now and the conflict list. The work itself is in `zn-ui-state`
//! (`backend/zotero_local_sync.rs`); this file only draws it and forwards clicks.

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Div, Entity, FontWeight, Hsla, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Subscription, div, px,
};
use zn_i18n::MsgId;
use zn_ui_state::{
    AppState, ZoteroFolderSource, ZoteroLocalConflict, ZoteroLocalState, ZoteroLocalView,
};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput, button, icon, toggle_switch, tr,
    tr_args, tr_plural,
};

use crate::controls::{BadgeTone, setting_row, setting_row_block, status_badge};
use crate::sections::SettingMeta;
use crate::view::SettingsView;

/// Screen-side state of the Zotero rows (the settings page keeps one of these).
pub(crate) struct ZoteroLocalSection {
    state: Entity<AppState>,
    /// Paste a folder path here; Enter checks it.
    path_input: Entity<ZnTextInput>,
    /// "I have a backup, turn on" is showing.
    confirming_write: bool,
    _subscription: Subscription,
}

impl ZoteroLocalSection {
    pub(crate) fn new(state: Entity<AppState>, cx: &mut Context<SettingsView>) -> Self {
        let path_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::SettingsPasteFolderPathPh), cx)
                .with_bordered()
                .with_font_size(12.5)
        });
        let app = state.clone();
        let input = path_input.clone();
        let subscription = cx.subscribe(
            &path_input,
            move |_this, _emitter, event: &TextInputEvent, cx| zn_ui_theme::hot_call(|| match event {
                TextInputEvent::Submit(text) => {
                    let dir = text.trim().to_owned();
                    if !dir.is_empty() {
                        app.update(cx, |s, cx| s.zotero_local_validate(dir, cx));
                    }
                }
                TextInputEvent::Cancel => {
                    input.update(cx, |inp, cx| inp.set_text("", cx));
                    cx.notify();
                }
                TextInputEvent::Changed(_) => {}
            }),
        );
        Self {
            state,
            path_input,
            confirming_write: false,
            _subscription: subscription,
        }
    }

    /// Draw one of the rows (`sync.local.enable`, `.folder`, `.write`, `.status`).
    pub(crate) fn render_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let view = self.state.read(cx).zotero_local_view();
        match meta.id {
            "sync.local.enable" => self.enable_row(meta, last, &view, theme),
            "sync.local.folder" => self.folder_row(meta, last, &view, theme, cx),
            "sync.local.write" => self.write_row(meta, last, &view, theme, cx),
            _ => self.status_row(meta, last, &view, theme),
        }
    }

    // ------------------------------------------------------------------------------ the switch

    fn enable_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        view: &ZoteroLocalView,
        theme: &ThemeTokens,
    ) -> Div {
        let (label, tone) = state_badge(view);
        let on = view.on;
        let state = self.state.clone();
        let ctrl = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .child(status_badge(label, tone, theme))
            .child(
                toggle_switch("settings-zotero-local-on", on, theme).on_click(
                    move |_ev, _window, cx| {
                        state.update(cx, |s, cx| s.switch_zotero_local_sync(!on, cx));
                    },
                ),
            )
            .into_any_element();
        setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, ctrl, theme)
    }

    // ---------------------------------------------------------------------------- the folder

    fn folder_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        view: &ZoteroLocalView,
        theme: &ThemeTokens,
        _cx: &mut Context<SettingsView>,
    ) -> Div {
        let source = match view.folder_source {
            ZoteroFolderSource::Environment => tr(MsgId::SettingsZlSourceEnv),
            ZoteroFolderSource::Chosen => tr(MsgId::SettingsZlSourceChosen),
            ZoteroFolderSource::Automatic => tr(MsgId::SettingsZlSourceAuto),
        };
        let found_note = if view.folder_found {
            (tr(MsgId::SettingsZlLibraryPresent), theme.muted_foreground)
        } else {
            (tr(MsgId::SettingsZlNoSqliteHere), theme.destructive)
        };

        let mut col = div().flex().flex_col().gap(px(8.)).w_full();
        col = col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted)
                .px(px(12.))
                .py(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(icon("folder-open", 14., theme.muted_foreground))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .font_family(theme.font_mono.clone())
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.foreground)
                                .child(if view.data_dir.is_empty() {
                                    tr(MsgId::SettingsZlNotFound)
                                } else {
                                    SharedString::from(view.data_dir.clone())
                                }),
                        )
                        .child(status_badge(source, BadgeTone::Muted, theme)),
                )
                .child(text_line(found_note.0, theme, found_note.1)),
        );

        // buttons
        let find_label = if view.finding {
            tr(MsgId::SettingsZlLooking)
        } else {
            tr(MsgId::SettingsZlFindZotero)
        };
        let find_state = self.state.clone();
        let browse_state = self.state.clone();
        let validate_state = self.state.clone();
        let in_use = view.data_dir.clone();
        let mut buttons = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(
                button(
                    "settings-zotero-local-find",
                    find_label,
                    Some("search"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    find_state.update(cx, |s, cx| s.zotero_local_find(cx));
                }),
            )
            .child(
                button(
                    "settings-zotero-local-browse",
                    zn_ui_theme::tr(zn_i18n::MsgId::ChromeBrowseEllipsis),
                    Some("folder-open"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    browse_state.update(cx, |s, cx| s.zotero_local_choose_folder(cx));
                }),
            )
            .child(
                button(
                    "settings-zotero-local-validate",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsValidateBtn),
                    Some("shield-check"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    let dir = in_use.clone();
                    validate_state.update(cx, |s, cx| s.zotero_local_validate(dir, cx));
                }),
            );
        if view.folder_source == ZoteroFolderSource::Chosen {
            let auto_state = self.state.clone();
            buttons = buttons.child(
                button(
                    "settings-zotero-local-auto",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsUseAutomatic),
                    Some("rotate-ccw"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    auto_state.update(cx, |s, cx| s.zotero_local_use_folder(None, cx));
                }),
            );
        }
        col = col.child(buttons);
        col = col.child(div().w_full().max_w(px(380.)).child(self.path_input.clone()));

        // result of the last check
        if let Some(check) = &view.checked {
            let tone = if check.readable {
                theme.muted_foreground
            } else {
                theme.destructive
            };
            let use_state = self.state.clone();
            let dismiss_state = self.state.clone();
            let use_dir = check.dir.clone();
            let mut note = div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border)
                .px(px(12.))
                .py(px(8.))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(check.dir.clone()),
                )
                .child(text_line(check.summary.clone(), theme, tone));
            if let Some(details) = &check.details {
                note = note.child(text_line(details.clone(), theme, theme.muted_foreground));
            }
            let mut actions = div().flex().flex_row().gap(px(8.));
            if check.has_database {
                actions = actions.child(
                    button(
                        "settings-zotero-local-use-checked",
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsUseThisFolder),
                        None,
                        ButtonVariant::Primary,
                        26.,
                        theme,
                    )
                    .on_click(move |_ev, _window, cx| {
                        let dir = use_dir.clone();
                        use_state.update(cx, |s, cx| s.zotero_local_use_folder(Some(dir), cx));
                    }),
                );
            }
            actions = actions.child(
                button(
                    "settings-zotero-local-dismiss-check",
                    zn_ui_theme::tr(zn_i18n::MsgId::ListDismiss),
                    None,
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    dismiss_state.update(cx, |s, cx| s.zotero_local_clear_check(cx));
                }),
            );
            col = col.child(note.child(actions));
        }

        // result of Find Zotero
        if let Some(located) = &view.located {
            let mut summary = String::new();
            summary.push_str(
                if located.running {
                    tr(MsgId::SettingsZlOpenNow)
                } else {
                    tr(MsgId::SettingsZlNotOpen)
                }
                .as_ref(),
            );
            if let Some(exe) = &located.installed_exe {
                summary.push_str(
                    tr_args(MsgId::SettingsZlInstalledAt, &[("exe", exe.as_str())]).as_ref(),
                );
            }
            summary.push_str(
                match &located.base_attachment_path {
                    Some(base) => {
                        tr_args(MsgId::SettingsZlBaseFolderIs, &[("base", base.as_str())])
                    }
                    None => tr(MsgId::SettingsZlNoBaseFolder),
                }
                .as_ref(),
            );
            let mut list = div().flex().flex_col().gap(px(6.));
            list = list.child(text_line(summary, theme, theme.muted_foreground));
            if located.candidates.is_empty() {
                list = list.child(text_line(
                    tr(MsgId::SettingsZlNoFolderFound),
                    theme,
                    theme.destructive,
                ));
            }
            for (idx, c) in located.candidates.iter().enumerate() {
                let state = self.state.clone();
                let dir = c.dir.clone();
                let usable = c.has_database && !c.in_use;
                let heading = if c.recommended {
                    tr_args(MsgId::SettingsZlRecommendedDir, &[("dir", c.dir.as_str())])
                } else {
                    SharedString::from(c.dir.clone())
                };
                let label = if c.in_use {
                    tr(MsgId::SettingsStatusInUse)
                } else {
                    tr(MsgId::SettingsBtnUse)
                };
                let variant = if c.recommended && !c.in_use {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Outline
                };
                let mut use_button = button(
                    ("settings-zotero-local-candidate", idx),
                    label,
                    None,
                    variant,
                    26.,
                    theme,
                );
                if usable {
                    use_button = use_button.on_click(move |_ev, _window, cx| {
                        let dir = dir.clone();
                        state.update(cx, |s, cx| s.zotero_local_use_folder(Some(dir), cx));
                    });
                }
                list = list.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .justify_between()
                        .gap(px(12.))
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(theme.border)
                        .p(px(8.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .child(heading),
                                )
                                .child(text_line(c.summary.clone(), theme, theme.muted_foreground)),
                        )
                        .child(use_button),
                );
            }
            col = col.child(list);
        }

        setting_row_block(
            crate::sections::localized_setting_label(meta).as_ref(),
            crate::sections::localized_setting_description(meta).as_deref(),
            last,
            col.into_any_element(),
            theme,
        )
    }

    // ------------------------------------------------------------------------------ writing

    fn write_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        view: &ZoteroLocalView,
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let writing = view.status.write_enabled && view.on;
        let sync_on = view.on;
        let mut col = div().flex().flex_col().gap(px(8.)).w_full();

        let summary = if !sync_on {
            tr(MsgId::SettingsZlTurnOnFirst)
        } else if view.status.same_account {
            tr(MsgId::SettingsZlSameAccountNote)
        } else if writing {
            match &view.status.last_written_at {
                Some(at) => {
                    let when = short_time(at);
                    tr_args(
                        MsgId::SettingsZlWriteOnLastWritten,
                        &[("when", when.as_str())],
                    )
                }
                None => tr(MsgId::SettingsZlWriteOnNothingYet),
            }
        } else {
            tr(MsgId::SettingsZlWriteOffNote)
        };
        let toggle = toggle_switch("settings-zotero-local-write", writing, theme).on_click(
            cx.listener(move |this, _ev, _window, cx| {
                if !sync_on {
                    return;
                }
                if writing {
                    this.zotero_local.confirming_write = false;
                    this.zotero_local
                        .state
                        .clone()
                        .update(cx, |s, cx| s.set_zotero_local_write(false, cx));
                } else {
                    this.zotero_local.confirming_write = true;
                    cx.notify();
                }
            }),
        );
        col = col.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.))
                .child(toggle)
                .child(text_line(summary, theme, theme.muted_foreground)),
        );

        if self.confirming_write && !writing && sync_on {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.warning)
                    .px(px(12.))
                    .py(px(10.))
                    .child(text_line(tr(MsgId::SettingsZlWriteWarning), theme, theme.foreground))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.))
                            .child(
                                button(
                                    "settings-zotero-local-write-cancel",
                                    zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
                                    None,
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.zotero_local.confirming_write = false;
                                    cx.notify();
                                })),
                            )
                            .child(
                                button(
                                    "settings-zotero-local-write-confirm",
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsBackupTurnOn),
                                    None,
                                    ButtonVariant::Primary,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.zotero_local.confirming_write = false;
                                    this.zotero_local
                                        .state
                                        .clone()
                                        .update(cx, |s, cx| s.set_zotero_local_write(true, cx));
                                })),
                            ),
                    ),
            );
        }
        if writing && let Some(backup) = &view.status.last_backup {
            col = col.child(text_line(
                tr_args(MsgId::SettingsZlLastBackup, &[("backup", backup.as_str())]),
                theme,
                theme.muted_foreground,
            ));
        }
        if writing && !view.status.same_account && view.status.state == ZoteroLocalState::Running {
            col = col.child(text_line(
                tr(MsgId::SettingsZlOpenWaitNote),
                theme,
                theme.muted_foreground,
            ));
        }

        setting_row_block(
            crate::sections::localized_setting_label(meta).as_ref(),
            crate::sections::localized_setting_description(meta).as_deref(),
            last,
            col.into_any_element(),
            theme,
        )
    }

    // ------------------------------------------------------------------------------- status

    fn status_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        view: &ZoteroLocalView,
        theme: &ThemeTokens,
    ) -> Div {
        let status = &view.status;
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .w_full();

        if !view.on {
            col = col.child(text_line(
                tr(MsgId::SettingsZlSyncOff),
                theme,
                theme.muted_foreground,
            ));
        } else {
            let read = match &status.last_read_at {
                Some(at) => {
                    let when = short_time(at);
                    tr_args(MsgId::SettingsZlReadAt, &[("when", when.as_str())])
                }
                None => tr(MsgId::SettingsZlNotReadYet),
            };
            let waiting = match status.pending {
                _ if status.same_account => tr(MsgId::SettingsZlChangesViaOrg),
                0 => tr(MsgId::SettingsZlNothingWaiting),
                n => {
                    let n_s = n.to_string();
                    tr_plural(
                        MsgId::SettingsZlChangesWaiting,
                        n as u64,
                        &[("n", n_s.as_str())],
                    )
                }
            };
            let conflicts = {
                let n_s = status.conflicts.to_string();
                tr_plural(
                    MsgId::SettingsZlConflictsCount,
                    status.conflicts as u64,
                    &[("n", n_s.as_str())],
                )
            };
            let (state_label, _) = state_badge(view);
            col = col.child(text_line(
                tr_args(
                    MsgId::SettingsZlStatusLine,
                    &[
                        ("state", state_label.as_str()),
                        ("read", read.as_ref()),
                        ("waiting", waiting.as_ref()),
                        ("conflicts", conflicts.as_ref()),
                    ],
                ),
                theme,
                theme.muted_foreground,
            ));
            if let Some(err) = &status.last_error {
                col = col.child(text_line(err.clone(), theme, theme.destructive));
            }
            let sync_state = self.state.clone();
            let can_sync = status.state != ZoteroLocalState::Missing && !status.busy;
            let mut sync_button = button(
                "settings-zotero-local-sync-now",
                if status.busy {
                    tr(MsgId::StatusSyncing)
                } else {
                    tr(MsgId::SettingsZlSyncNow)
                },
                Some("refresh-cw"),
                ButtonVariant::Primary,
                28.,
                theme,
            );
            if can_sync {
                sync_button = sync_button.on_click(move |_ev, _window, cx| {
                    sync_state.update(cx, |s, cx| {
                        s.zotero_local_sync_now(cx);
                    });
                });
            }
            col = col.child(div().flex().flex_row().child(sync_button));

            col = col.child(text_line(
                tr(MsgId::SettingsZlConflictsExplainer),
                theme,
                theme.muted_foreground,
            ));
            if !view.conflicts.is_empty() {
                col = col.child(self.conflict_list(&view.conflicts, theme));
            }
        }

        setting_row_block(
            crate::sections::localized_setting_label(meta).as_ref(),
            crate::sections::localized_setting_description(meta).as_deref(),
            last,
            col.into_any_element(),
            theme,
        )
    }

    fn conflict_list(&self, conflicts: &[ZoteroLocalConflict], theme: &ThemeTokens) -> AnyElement {
        let mut list = div().flex().flex_col().gap(px(6.)).w_full();
        for (idx, c) in conflicts.iter().enumerate() {
            let state = self.state.clone();
            let id = c.id;
            let kept = if c.kept_zotero {
                tr(MsgId::SettingsZlKeptZotero)
            } else {
                tr(MsgId::SettingsZlKeptYours)
            };
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border)
                    .px(px(10.))
                    .py(px(6.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(c.title.clone()),
                            )
                            .child(text_line(
                                format!("{kept} · {} · {}", c.kind, short_time(&c.at)),
                                theme,
                                theme.muted_foreground,
                            )),
                    )
                    .child(
                        button(
                            ("settings-zotero-local-dismiss", idx),
                            zn_ui_theme::tr(zn_i18n::MsgId::ListDismiss),
                            None,
                            ButtonVariant::Outline,
                            24.,
                            theme,
                        )
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| s.zotero_local_dismiss_conflict(Some(id), cx));
                        }),
                    ),
            );
        }
        if conflicts.len() > 1 {
            let state = self.state.clone();
            list = list.child(
                div().flex().flex_row().justify_end().child(
                    button(
                        "settings-zotero-local-dismiss-all",
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsDismissAll),
                        None,
                        ButtonVariant::Ghost,
                        24.,
                        theme,
                    )
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| s.zotero_local_dismiss_conflict(None, cx));
                    }),
                ),
            );
        }
        list.into_any_element()
    }
}

/// The badge beside the switch and the first words of the status line.
fn state_badge(view: &ZoteroLocalView) -> (String, BadgeTone) {
    if !view.supported {
        return (tr(MsgId::SettingsZlNeedsSavedLib).to_string(), BadgeTone::Muted);
    }
    if !view.on {
        return (tr(MsgId::CommonOff).to_string(), BadgeTone::Muted);
    }
    if view.status.busy {
        return (tr(MsgId::StatusSyncing).to_string(), BadgeTone::Primary);
    }
    match view.status.state {
        ZoteroLocalState::Off => (tr(MsgId::CommonOff).to_string(), BadgeTone::Muted),
        ZoteroLocalState::Starting => (tr(MsgId::SettingsZlReadingZotero).to_string(), BadgeTone::Primary),
        ZoteroLocalState::Closed => (tr(MsgId::SettingsZlZoteroClosed).to_string(), BadgeTone::Success),
        ZoteroLocalState::Running => (tr(MsgId::SettingsZlZoteroOpen).to_string(), BadgeTone::Primary),
        ZoteroLocalState::Missing => (tr(MsgId::SettingsZlZoteroNotFound).to_string(), BadgeTone::Warning),
        ZoteroLocalState::Error => (tr(MsgId::SettingsZlZoteroUnreadable).to_string(), BadgeTone::Error),
    }
}

/// "2026-10-30T11:15:00Z" as "2026-10-30 11:15".
fn short_time(iso: &str) -> String {
    iso.get(..16).unwrap_or(iso).replace('T', " ")
}

fn text_line(text: impl Into<SharedString>, theme: &ThemeTokens, color: Hsla) -> Div {
    div()
        .text_size(px(12. * theme.scale))
        .text_color(color)
        .child(text.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_ui_state::{ZoteroLocalStatus, ZoteroFolderSource};

    fn view(on: bool, state: ZoteroLocalState) -> ZoteroLocalView {
        let mut status = ZoteroLocalStatus::off("D");
        status.state = state;
        ZoteroLocalView {
            supported: true,
            on,
            status,
            conflicts: Vec::new(),
            data_dir: "D".to_owned(),
            folder_source: ZoteroFolderSource::Automatic,
            folder_found: true,
            finding: false,
            located: None,
            checked: None,
        }
    }

    #[test]
    fn the_badge_tells_whether_zotero_is_reachable() {
        assert_eq!(state_badge(&view(false, ZoteroLocalState::Off)).0, "Off");
        assert_eq!(state_badge(&view(true, ZoteroLocalState::Closed)).0, "Zotero closed");
        assert_eq!(state_badge(&view(true, ZoteroLocalState::Running)).0, "Zotero open");
        assert_eq!(state_badge(&view(true, ZoteroLocalState::Missing)).0, "Zotero not found");
        assert_eq!(state_badge(&view(true, ZoteroLocalState::Error)).0, "Zotero unreadable");
        let mut busy = view(true, ZoteroLocalState::Closed);
        busy.status.busy = true;
        assert_eq!(state_badge(&busy).0, "Syncing…");
        let mut demo = view(false, ZoteroLocalState::Off);
        demo.supported = false;
        assert_eq!(state_badge(&demo).0, "Needs a saved library");
    }

    #[test]
    fn the_sync_page_lists_the_zotero_on_this_computer_rows_and_search_finds_them() {
        use crate::sections::{SectionId, matching_settings_for_section, query_tokens};
        let rows = matching_settings_for_section(SectionId::Sync, &[]);
        let ours: Vec<&str> = rows
            .iter()
            .map(|r| r.id)
            .filter(|id| id.starts_with("sync.local."))
            .collect();
        assert_eq!(
            ours,
            vec![
                "sync.local.enable",
                "sync.local.folder",
                "sync.local.write",
                "sync.local.status"
            ]
        );
        let enable = rows.iter().find(|r| r.id == "sync.local.enable").unwrap();
        assert_eq!(enable.label, "Sync with Zotero on this computer");
        let found = matching_settings_for_section(SectionId::Sync, &query_tokens("find zotero"));
        assert!(found.iter().any(|r| r.id == "sync.local.folder"));
        let found = matching_settings_for_section(SectionId::Sync, &query_tokens("backup"));
        assert!(found.iter().any(|r| r.id == "sync.local.write"));
    }

    #[test]
    fn times_show_date_and_minutes() {
        assert_eq!(short_time("2026-10-30T11:15:42Z"), "2026-10-30 11:15");
        assert_eq!(short_time("soon"), "soon");
    }
}
