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
use zn_ui_state::{
    AppState, ZoteroFolderSource, ZoteroLocalConflict, ZoteroLocalState, ZoteroLocalView,
};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput, button, icon, toggle_switch,
};

use crate::controls::{BadgeTone, setting_row, setting_row_block, status_badge};
use crate::sections::SettingMeta;
use crate::view::SettingsView;

/// What the person is shown before writing into Zotero's database is switched on.
const WRITE_WARNING: &str = "This writes directly into Zotero's database (zotero.sqlite) and storage folder, \
only while Zotero is closed. A backup of zotero.sqlite is made before every write session (the last 2, and \
the first of each of the last 5 days of writing, are kept in the zotero-next-backups folder). Make your own \
backup of the Zotero data folder first if you want \
extra safety. If a write fails, nothing is changed in Zotero and syncing pauses until you press Sync now.";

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
            ZnTextInput::new("Paste a folder path, then press Enter", cx)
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
        setting_row(meta.label, meta.description, last, ctrl, theme)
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
            ZoteroFolderSource::Environment => "Set outside the app (ZN_ZOTERO_DIR)",
            ZoteroFolderSource::Chosen => "Chosen here",
            ZoteroFolderSource::Automatic => "Found from Zotero's settings",
        };
        let found_note = if view.folder_found {
            ("Zotero's library is in this folder.", theme.muted_foreground)
        } else {
            (
                "No zotero.sqlite here. Use Find Zotero or Browse… to pick the right folder.",
                theme.destructive,
            )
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
                                    "Not found".to_owned()
                                } else {
                                    view.data_dir.clone()
                                }),
                        )
                        .child(status_badge(source, BadgeTone::Muted, theme)),
                )
                .child(text_line(found_note.0, theme, found_note.1)),
        );

        // buttons
        let find_label = if view.finding { "Looking…" } else { "Find Zotero" };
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
                    "Browse…",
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
                    "Validate",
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
                    "Use automatic",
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
                        "Use this folder",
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
                    "Dismiss",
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
            summary.push_str(if located.running {
                "Zotero is open right now. "
            } else {
                "Zotero is not open. "
            });
            if let Some(exe) = &located.installed_exe {
                summary.push_str(&format!("It is installed at {exe}. "));
            }
            summary.push_str(&match &located.base_attachment_path {
                Some(base) => format!("Its linked-file base folder is {base}."),
                None => "It has no linked-file base folder set.".to_owned(),
            });
            let mut list = div().flex().flex_col().gap(px(6.));
            list = list.child(text_line(summary, theme, theme.muted_foreground));
            if located.candidates.is_empty() {
                list = list.child(text_line(
                    "No Zotero data folder was found in the usual places. Use Browse… to pick one.",
                    theme,
                    theme.destructive,
                ));
            }
            for (idx, c) in located.candidates.iter().enumerate() {
                let state = self.state.clone();
                let dir = c.dir.clone();
                let usable = c.has_database && !c.in_use;
                let heading = if c.recommended {
                    format!("{} (the one Zotero uses)", c.dir)
                } else {
                    c.dir.clone()
                };
                let label = if c.in_use { "In use" } else { "Use" };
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
            meta.label,
            meta.description,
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
            "Turn on syncing with Zotero above first.".to_owned()
        } else if view.status.same_account {
            "Not needed: Zotero uses the same zotero.org account, so it gets your changes from there.".to_owned()
        } else if writing {
            match &view.status.last_written_at {
                Some(at) => format!("On. Last written {}.", short_time(at)),
                None => "On. Nothing has been written yet.".to_owned(),
            }
        } else {
            "Off. Zotero's changes still come in.".to_owned()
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
                    .child(text_line(WRITE_WARNING, theme, theme.foreground))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.))
                            .child(
                                button(
                                    "settings-zotero-local-write-cancel",
                                    "Cancel",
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
                                    "I have a backup, turn on",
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
                format!("Last backup: {backup}"),
                theme,
                theme.muted_foreground,
            ));
        }
        if writing && !view.status.same_account && view.status.state == ZoteroLocalState::Running {
            col = col.child(text_line(
                "Zotero is open, so nothing is written right now. Changes made here wait until you close it.",
                theme,
                theme.muted_foreground,
            ));
        }

        setting_row_block(
            meta.label,
            meta.description,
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
                "Syncing with Zotero on this computer is off.",
                theme,
                theme.muted_foreground,
            ));
        } else {
            let read = match &status.last_read_at {
                Some(at) => format!("Read {}", short_time(at)),
                None => "Not read yet".to_owned(),
            };
            let waiting = match status.pending {
                _ if status.same_account => "your changes reach Zotero through zotero.org".to_owned(),
                0 => "nothing waiting to write".to_owned(),
                1 => "1 change waiting to write".to_owned(),
                n => format!("{n} changes waiting to write"),
            };
            let conflicts = match status.conflicts {
                1 => "1 conflict".to_owned(),
                n => format!("{n} conflicts"),
            };
            let (state_label, _) = state_badge(view);
            col = col.child(text_line(
                format!("{state_label}. {read}; {waiting}; {conflicts}"),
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
                if status.busy { "Syncing…" } else { "Sync now" },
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
                "Changes made here and in Zotero are combined. If both changed the same field, the newer value is kept and the other version is listed below.",
                theme,
                theme.muted_foreground,
            ));
            if !view.conflicts.is_empty() {
                col = col.child(self.conflict_list(&view.conflicts, theme));
            }
        }

        setting_row_block(
            meta.label,
            meta.description,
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
                "Zotero's version was kept"
            } else {
                "Your version was kept"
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
                            "Dismiss",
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
                        "Dismiss all",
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
        return ("Needs a saved library".to_owned(), BadgeTone::Muted);
    }
    if !view.on {
        return ("Off".to_owned(), BadgeTone::Muted);
    }
    if view.status.busy {
        return ("Syncing…".to_owned(), BadgeTone::Primary);
    }
    match view.status.state {
        ZoteroLocalState::Off => ("Off".to_owned(), BadgeTone::Muted),
        ZoteroLocalState::Starting => ("Reading Zotero…".to_owned(), BadgeTone::Primary),
        ZoteroLocalState::Closed => ("Zotero closed".to_owned(), BadgeTone::Success),
        ZoteroLocalState::Running => ("Zotero open".to_owned(), BadgeTone::Primary),
        ZoteroLocalState::Missing => ("Zotero not found".to_owned(), BadgeTone::Warning),
        ZoteroLocalState::Error => ("Zotero unreadable".to_owned(), BadgeTone::Error),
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
