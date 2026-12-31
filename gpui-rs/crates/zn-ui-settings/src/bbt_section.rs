//! Settings > Better BibTeX: the citation key formula (with a live preview), key options,
//! "Refresh all citation keys", export options, the "Copy Citation Key" format, and the list of
//! automatic exports.
//!
//! Ported from `gpui-ui/src/features/bbt/Settings.tsx`. The settings, keys and exports live in
//! `zn_ui_state::backend::bbt_app` (over `zn_services::bbt_service`); this file draws them.

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, PathPromptOptions, WeakEntity};
use gpui::{
    Anchor, AnyElement, App, AppContext, Context, Div, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Window, anchored, deferred, div, px,
};
use zn_i18n::MsgId;
use zn_services::bbt_service::{
    AutoExport, AutoExportStatus, BbtExportFormat, BbtSettings, DoiAndUrl, FormulaPreview,
    quick_copy_name,
};
use zn_ui_state::{AppState, Collection, ToastKind};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput, button, format_number, icon,
    toggle_switch, tr, tr_args, tr_plural, with_alpha,
};

use crate::controls::{choice_dropdown_str, segmented, setting_row, setting_row_block};
use crate::sections::SettingMeta;
use crate::view::SettingsView;

/// Quick Copy formats: setting name, label, example.
const QUICK_COPY_OPTIONS: &[(&str, &str, Option<&str>)] = &[
    ("latex", "LaTeX \\cite", Some("\\cite{key}")),
    ("pandoc", "Pandoc", Some("[@key]")),
    ("key", "Citation key", Some("key")),
    ("biblatex", "BibLaTeX \\autocite", Some("\\autocite{key}")),
    ("textcite", "\\textcite", Some("@key")),
    ("org-mode", "Org-mode", Some("[cite:@key]")),
    ("typst", "Typst", Some("@key")),
];

/// Export formats: setting name, label (and, in `format_extension`, the file extension).
const FORMAT_OPTIONS: &[(&str, &str, Option<&str>)] = &[
    ("betterbibtex", "Better BibTeX", None),
    ("betterbiblatex", "Better BibLaTeX", None),
    ("bettercsljson", "Better CSL JSON", None),
    ("bettercslyaml", "Better CSL YAML", None),
];

#[cfg(not(target_arch = "wasm32"))]
fn format_extension(format: &str) -> &'static str {
    match format {
        "bettercsljson" => "json",
        "bettercslyaml" => "yml",
        _ => "bib",
    }
}

fn format_label(format: &str) -> &str {
    FORMAT_OPTIONS
        .iter()
        .find(|(v, _, _)| *v == format)
        .map(|(_, l, _)| *l)
        .unwrap_or(format)
}

/// A text box on this page.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Formula,
    SkipWords,
    Postfix,
    UnsafeChars,
    Command,
    Delay,
    Idle,
}

impl Field {
    fn setting(self) -> &'static str {
        match self {
            Self::Formula => "citekeyFormat",
            Self::SkipWords => "skipWords",
            Self::Postfix => "postfix",
            Self::UnsafeChars => "citekeyUnsafeChars",
            Self::Command => "citeCommand",
            Self::Delay => "autoExportDelay",
            Self::Idle => "autoExportIdle",
        }
    }
}

/// The state of this page that is not a saved setting: its text boxes, the formula preview and
/// the "add an automatic export" form.
pub(crate) struct BbtSettingsUi {
    state: Entity<AppState>,
    formula_input: Entity<ZnTextInput>,
    skip_input: Entity<ZnTextInput>,
    postfix_input: Entity<ZnTextInput>,
    unsafe_input: Entity<ZnTextInput>,
    command_input: Entity<ZnTextInput>,
    delay_input: Entity<ZnTextInput>,
    idle_input: Entity<ZnTextInput>,
    path_input: Entity<ZnTextInput>,
    preview: FormulaPreview,
    add_format: &'static str,
    add_scope: Option<String>,
    add_idle: bool,
    add_bidirectional: bool,
    open_dropdown: Option<&'static str>,
    _subs: Vec<Subscription>,
}

fn make_input(
    cx: &mut Context<SettingsView>,
    placeholder: &'static str,
    value: String,
) -> Entity<ZnTextInput> {
    cx.new(|cx| {
        ZnTextInput::new(placeholder, cx)
            .with_value(value)
            .with_bordered()
            .with_font_size(12.5)
    })
}

fn watch(
    cx: &mut Context<SettingsView>,
    input: &Entity<ZnTextInput>,
    field: Field,
) -> Subscription {
    cx.subscribe(input, move |this, _, event: &TextInputEvent, cx| zn_ui_theme::hot_call(|| match event {
        TextInputEvent::Changed(text) => {
            if field == Field::Formula {
                this.bbt.formula_changed(text, cx);
            }
            cx.notify();
        }
        TextInputEvent::Submit(text) => commit(this, field, text.clone(), cx),
        TextInputEvent::Cancel => {
            this.bbt.sync_inputs(cx);
            cx.notify();
        }
    }))
}

fn seconds_text(n: f64) -> String {
    if n.fract() == 0.0 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// Save the text of one box. A bad value is explained and the box goes back to the saved one.
fn commit(this: &mut SettingsView, field: Field, text: String, cx: &mut Context<SettingsView>) {
    let state = this.bbt.state.clone();
    let name = field.setting();
    match field {
        Field::Delay | Field::Idle => match text.trim().parse::<f64>() {
            Ok(n) if n.is_finite() && n >= 0.0 => {
                let _ = state.update(cx, |s, cx| s.bbt_set_number(name, n, cx));
            }
            _ => state.update(cx, |s, cx| {
                s.toast(
                    tr(MsgId::SettingsBbtEnterSeconds),
                    Some(tr(MsgId::SettingsBbtSecondsHint).to_string()),
                    ToastKind::Error,
                    cx,
                );
            }),
        },
        Field::Formula => {
            if text.trim().is_empty() || !this.bbt.preview.ok {
                let why = this_error(&text).or_else(|| this.bbt.preview.error.clone());
                state.update(cx, |s, cx| {
                    s.toast(
                        tr(MsgId::SettingsBbtFormulaInvalid),
                        why,
                        ToastKind::Error,
                        cx,
                    );
                });
            } else {
                let _ = state.update(cx, |s, cx| s.bbt_set_text(name, text.trim(), cx));
            }
        }
        Field::UnsafeChars => {
            let _ = state.update(cx, |s, cx| s.bbt_set_text(name, &text, cx));
        }
        _ => {
            let _ = state.update(cx, |s, cx| s.bbt_set_text(name, text.trim(), cx));
        }
    }
    this.bbt.sync_inputs(cx);
    cx.notify();
}

fn this_error(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        Some(tr(MsgId::SettingsBbtFormulaEmptyHint).to_string())
    } else {
        None
    }
}

impl BbtSettingsUi {
    pub(crate) fn new(state: Entity<AppState>, cx: &mut Context<SettingsView>) -> Self {
        let s = state.read(cx).bbt_settings();
        let preview = state.read(cx).bbt_formula_preview(&s.citekey_format);
        let formula_input = make_input(
            cx,
            "auth.lower + shorttitle(3,3) + year",
            s.citekey_format.clone(),
        );
        let skip_input = make_input(cx, "a,an,the,of", s.skip_words.clone());
        let postfix_input = make_input(cx, "%(a)s", s.postfix.clone());
        let unsafe_input = make_input(cx, "", s.citekey_unsafe_chars.clone());
        let command_input = make_input(cx, "cite", s.cite_command.clone());
        let delay_input = make_input(cx, "5", seconds_text(s.auto_export_delay));
        let idle_input = make_input(cx, "30", seconds_text(s.auto_export_idle));
        let path_input = make_input(
            cx,
            if cfg!(target_os = "windows") {
                "C:\\Users\\me\\refs.bib"
            } else {
                "/home/me/refs.bib"
            },
            String::new(),
        );
        let subs = vec![
            watch(cx, &formula_input, Field::Formula),
            watch(cx, &skip_input, Field::SkipWords),
            watch(cx, &postfix_input, Field::Postfix),
            watch(cx, &unsafe_input, Field::UnsafeChars),
            watch(cx, &command_input, Field::Command),
            watch(cx, &delay_input, Field::Delay),
            watch(cx, &idle_input, Field::Idle),
            cx.subscribe(&path_input, |this, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit(_) => this.bbt.add_export(cx),
                _ => cx.notify(),
            }),
        ];
        Self {
            state,
            formula_input,
            skip_input,
            postfix_input,
            unsafe_input,
            command_input,
            delay_input,
            idle_input,
            path_input,
            preview,
            add_format: "betterbibtex",
            add_scope: None,
            add_idle: false,
            add_bidirectional: false,
            open_dropdown: None,
            _subs: subs,
        }
    }

    fn formula_changed(&mut self, text: &str, cx: &mut Context<SettingsView>) {
        self.preview = if text.trim().is_empty() {
            FormulaPreview {
                ok: false,
                error: Some(tr(MsgId::SettingsBbtFormulaEmpty).to_string()),
                ..Default::default()
            }
        } else {
            self.state.read(cx).bbt_formula_preview(text)
        };
    }

    /// Put the saved values back into the boxes.
    fn sync_inputs(&mut self, cx: &mut Context<SettingsView>) {
        let s = self.state.read(cx).bbt_settings();
        let set = |input: &Entity<ZnTextInput>, v: String, cx: &mut Context<SettingsView>| {
            input.update(cx, |inp, cx| inp.set_text(v, cx));
        };
        set(&self.formula_input, s.citekey_format.clone(), cx);
        set(&self.skip_input, s.skip_words.clone(), cx);
        set(&self.postfix_input, s.postfix.clone(), cx);
        set(&self.unsafe_input, s.citekey_unsafe_chars.clone(), cx);
        set(&self.command_input, s.cite_command.clone(), cx);
        set(&self.delay_input, seconds_text(s.auto_export_delay), cx);
        set(&self.idle_input, seconds_text(s.auto_export_idle), cx);
        self.formula_changed(&s.citekey_format, cx);
    }

    /// Add the automatic export described by the form.
    fn add_export(&mut self, cx: &mut Context<SettingsView>) {
        let path = self.path_input.read(cx).text().trim().to_owned();
        if path.is_empty() {
            return;
        }
        let state = self.state.clone();
        let format = self.add_format;
        let scope = self.add_scope.clone();
        let idle = self.add_idle;
        let bidirectional =
            matches!(format, "betterbibtex" | "betterbiblatex") && self.add_bidirectional;
        let added = state.update(cx, |s, cx| {
            s.bbt_add_auto_export_with_bidirectional(&path, format, scope, idle, bidirectional, cx)
        });
        if added.is_ok() {
            self.path_input.update(cx, |inp, cx| inp.set_text("", cx));
        }
        cx.notify();
    }
}

/// Draws one row of this page (every setting id starting with `bbt.`).
pub(crate) fn render_row(
    ui: &BbtSettingsUi,
    meta: &'static SettingMeta,
    last: bool,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let state = ui.state.clone();
    let s = state.read(cx).bbt_settings();
    match meta.id {
        "bbt.formula" => formula_row(ui, meta, last, &s, theme, cx),
        "bbt.refresh_all" => refresh_row(ui, meta, last, theme, cx),
        "bbt.auto_pin" => {
            let on = s.auto_pin_delay > 0.0;
            let ctrl = toggle_switch("settings-bbt-auto-pin", on, theme)
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        let _ = s.bbt_set_number("autoPinDelay", if on { 0.0 } else { 600.0 }, cx);
                    });
                })
                .into_any_element();
            setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, ctrl, theme)
        }
        "bbt.fold" => toggle_row(meta, last, "settings-bbt-fold", s.citekey_fold, "citekeyFold", &state, theme),
        "bbt.case" => toggle_row(
            meta,
            last,
            "settings-bbt-case",
            s.key_case_insensitive,
            "keyCaseInsensitive",
            &state,
            theme,
        ),
        "bbt.skip_words" => text_row(meta, last, Field::SkipWords, &ui.skip_input, &s.skip_words, 300., theme, cx),
        "bbt.postfix" => text_row(meta, last, Field::Postfix, &ui.postfix_input, &s.postfix, 140., theme, cx),
        "bbt.unsafe_chars" => text_row(
            meta,
            last,
            Field::UnsafeChars,
            &ui.unsafe_input,
            &s.citekey_unsafe_chars,
            200.,
            theme,
            cx,
        ),
        "bbt.ascii_bibtex" => toggle_row(
            meta,
            last,
            "settings-bbt-ascii-bibtex",
            s.ascii_bibtex,
            "asciiBibTeX",
            &state,
            theme,
        ),
        "bbt.ascii_biblatex" => toggle_row(
            meta,
            last,
            "settings-bbt-ascii-biblatex",
            s.ascii_biblatex,
            "asciiBibLaTeX",
            &state,
            theme,
        ),
        "bbt.brace" => toggle_row(
            meta,
            last,
            "settings-bbt-brace",
            s.export_brace_protection,
            "exportBraceProtection",
            &state,
            theme,
        ),
        "bbt.doi_url" => {
            let st = state.clone();
            let lbl_both = tr(MsgId::SettingsBbtDoiUrlBoth);
            let lbl_doi = tr(MsgId::SettingsBbtDoiUrlDoi);
            let lbl_url = tr(MsgId::SettingsBbtDoiUrlUrl);
            let ctrl = segmented(
                "settings-bbt-doi-url",
                s.doi_and_url,
                &[
                    (DoiAndUrl::Both, lbl_both.as_ref()),
                    (DoiAndUrl::Doi, lbl_doi.as_ref()),
                    (DoiAndUrl::Url, lbl_url.as_ref()),
                ],
                theme,
                move |v, _window, cx| {
                    let name = match v {
                        DoiAndUrl::Both => "both",
                        DoiAndUrl::Doi => "doi",
                        DoiAndUrl::Url => "url",
                    };
                    st.update(cx, |s, cx| {
                        let _ = s.bbt_set_text("doiAndUrl", name, cx);
                    });
                },
            )
            .into_any_element();
            setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, ctrl, theme)
        }
        "bbt.notes" => toggle_row(meta, last, "settings-bbt-notes", s.export_notes, "exportNotes", &state, theme),
        "bbt.extra_note" => toggle_row(
            meta,
            last,
            "settings-bbt-extra-note",
            s.export_extra_as_note,
            "exportExtraAsNote",
            &state,
            theme,
        ),
        "bbt.quick_copy" => quick_copy_row(ui, meta, last, &s, theme, cx),
        "bbt.cite_command" => text_row(meta, last, Field::Command, &ui.command_input, &s.cite_command, 140., theme, cx),
        "bbt.delay" => text_row(
            meta,
            last,
            Field::Delay,
            &ui.delay_input,
            &seconds_text(s.auto_export_delay),
            80.,
            theme,
            cx,
        ),
        "bbt.idle" => text_row(
            meta,
            last,
            Field::Idle,
            &ui.idle_input,
            &seconds_text(s.auto_export_idle),
            80.,
            theme,
            cx,
        ),
        "bbt.postscript" => setting_row(
            crate::sections::localized_setting_label(meta).as_ref(),
            crate::sections::localized_setting_description(meta).as_deref(),
            last,
            div()
                .text_size(px(11. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonOff))
                .into_any_element(),
            theme,
        ),
        "bbt.autoexports" => auto_exports_row(ui, meta, last, theme, cx),
        _ => setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, div().into_any_element(), theme),
    }
}

fn toggle_row(
    meta: &'static SettingMeta,
    last: bool,
    id: &'static str,
    on: bool,
    name: &'static str,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
) -> Div {
    let state = state.clone();
    let ctrl = toggle_switch(id, on, theme)
        .on_click(move |_ev, _window, cx| {
            state.update(cx, |s, cx| {
                let _ = s.bbt_set_flag(name, !on, cx);
            });
        })
        .into_any_element();
    setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, ctrl, theme)
}

#[allow(clippy::too_many_arguments)]
fn text_row(
    meta: &'static SettingMeta,
    last: bool,
    field: Field,
    input: &Entity<ZnTextInput>,
    saved: &str,
    width: f32,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let draft = input.read(cx).text().to_owned();
    let dirty = draft != saved;
    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(div().w(px(width)).child(input.clone()));
    if dirty {
        row = row.child(
            button(
                SharedString::from(format!("settings-bbt-apply-{}", field.setting())),
                zn_ui_theme::tr(zn_i18n::MsgId::CommonApply),
                None,
                ButtonVariant::Outline,
                28.,
                theme,
            )
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                commit(this, field, draft.clone(), cx);
            })),
        );
    }
    setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, row.into_any_element(), theme)
}

fn note_line(text: String, color: gpui::Hsla, theme: &ThemeTokens) -> Div {
    div()
        .text_size(px(12. * theme.scale))
        .text_color(color)
        .child(text)
}

fn formula_row(
    ui: &BbtSettingsUi,
    meta: &'static SettingMeta,
    last: bool,
    s: &BbtSettings,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let draft = ui.formula_input.read(cx).text().to_owned();
    let dirty = draft != s.citekey_format;
    let selected = ui.state.read(cx).primary_selected.is_some();
    let preview_line = if ui.preview.ok {
        let preview_key = ui
            .preview
            .preview
            .clone()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| tr(MsgId::SettingsBbtEmptyPreview).to_string());
        let line = if selected {
            tr_args(
                MsgId::SettingsBbtPreviewSelected,
                &[("key", preview_key.as_str())],
            )
        } else {
            tr_args(MsgId::SettingsBbtPreview, &[("key", preview_key.as_str())])
        };
        note_line(line.to_string(), theme.muted_foreground, theme)
    } else {
        let msg = ui.preview.error.clone().unwrap_or_default();
        note_line(
            match ui.preview.position {
                Some(p) if p >= 0 => {
                    let pos_s = (p + 1).to_string();
                    tr_args(
                        MsgId::SettingsBbtErrorAtChar,
                        &[("msg", msg.as_str()), ("pos", pos_s.as_str())],
                    )
                    .to_string()
                }
                _ => msg,
            },
            theme.destructive,
            theme,
        )
    };
    let mut buttons = div().flex().flex_row().items_center().gap(px(8.));
    if dirty && ui.preview.ok {
        let d = draft.clone();
        buttons = buttons.child(
            button(
                "settings-bbt-save-formula",
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsBbtSaveFormula),
                Some("save"),
                ButtonVariant::Primary,
                28.,
                theme,
            )
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                commit(this, Field::Formula, d.clone(), cx);
            })),
        );
    }
    if dirty {
        buttons = buttons.child(
            button(
                "settings-bbt-revert-formula",
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsBbtRevert),
                None,
                ButtonVariant::Outline,
                28.,
                theme,
            )
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.bbt.sync_inputs(cx);
                cx.notify();
            })),
        );
    }
    let ctrl = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .w_full()
        .child(ui.formula_input.clone())
        .child(preview_line)
        .child(buttons);
    setting_row_block(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, ctrl.into_any_element(), theme)
}

fn refresh_row(
    ui: &BbtSettingsUi,
    meta: &'static SettingMeta,
    last: bool,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let (refreshing, progress, stale) = {
        let st = ui.state.read(cx);
        let refreshing = st.bbt_refreshing_keys();
        let progress = st.bbt_refresh_progress();
        let stale = if refreshing { 0 } else { st.bbt_stale_keys() };
        (refreshing, progress, stale)
    };
    let description = if refreshing {
        tr(MsgId::SettingsBbtRegeneratingDesc).to_string()
    } else if stale > 0 {
        let stale_s = stale.to_string();
        tr_plural(
            MsgId::SettingsBbtStaleKeysDesc,
            stale as u64,
            &[("n", stale_s.as_str())],
        )
        .to_string()
    } else {
        crate::sections::localized_setting_description(meta)
            .map(|s| s.to_string())
            .unwrap_or_default()
    };
    let label = if refreshing {
        match progress {
            Some((done, total)) if total > 0 => {
                let done_s = format_number(done as i64);
                let total_s = format_number(total as i64);
                tr_args(
                    MsgId::SettingsBbtRefreshingProgress,
                    &[("done", done_s.as_str()), ("total", total_s.as_str())],
                )
            }
            _ => tr(MsgId::SettingsBbtRefreshing),
        }
    } else {
        tr(MsgId::SetRowBbtRefreshAllLbl)
    };
    let state = ui.state.clone();
    let mut btn = button(
        "settings-bbt-refresh-all",
        label,
        Some("refresh-cw"),
        if !refreshing && stale > 0 {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Outline
        },
        28.,
        theme,
    );
    if refreshing {
        btn = btn.opacity(0.65).cursor_default();
    } else {
        btn = btn.on_click(move |_ev, _window, cx| {
            state.update(cx, |s, cx| s.bbt_refresh_citekeys(None, cx));
        });
    }
    setting_row(
        crate::sections::localized_setting_label(meta).as_ref(),
        Some(description.as_str()),
        last,
        btn.into_any_element(),
        theme,
    )
}

fn quick_copy_row(
    ui: &BbtSettingsUi,
    meta: &'static SettingMeta,
    last: bool,
    s: &BbtSettings,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let open = ui.open_dropdown == Some("quick_copy");
    let toggle = cx.entity();
    let close = cx.entity();
    let state = ui.state.clone();
    let lbl_cite_key = tr(MsgId::SettingsBbtCitationKey);
    let quick_copy_options: Vec<(&'static str, &str, Option<&str>)> = QUICK_COPY_OPTIONS
        .iter()
        .map(|&(k, lbl, ex)| {
            if k == "key" {
                (k, lbl_cite_key.as_ref(), ex)
            } else {
                (k, lbl, ex)
            }
        })
        .collect();
    let ctrl = choice_dropdown_str(
        "settings-bbt-quick-copy",
        220.,
        &quick_copy_name(s.quick_copy),
        &quick_copy_options,
        open,
        theme,
        move |_window, cx| {
            toggle.update(cx, |this, cx| {
                this.bbt.open_dropdown = if this.bbt.open_dropdown == Some("quick_copy") {
                    None
                } else {
                    Some("quick_copy")
                };
                cx.notify();
            });
        },
        move |value: &'static str, _window: &mut Window, cx: &mut App| {
            state.update(cx, |s, cx| {
                let _ = s.bbt_set_text("quickCopy", value, cx);
            });
            close.update(cx, |this, cx| {
                this.bbt.open_dropdown = None;
                cx.notify();
            });
        },
    )
    .into_any_element();
    setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, ctrl, theme)
}

/// Where a collection sits: "Parent / Child".
fn collection_label(cols: &[Collection], c: &Collection) -> String {
    let mut parts = vec![c.name.clone()];
    let mut parent = c.parent_key.clone();
    let mut guard = 0;
    while let Some(pk) = parent {
        guard += 1;
        if guard > 16 {
            break;
        }
        match cols.iter().find(|x| x.key == pk) {
            Some(p) => {
                parts.push(p.name.clone());
                parent = p.parent_key.clone();
            }
            None => break,
        }
    }
    parts.reverse();
    parts.join(" / ")
}

#[cfg(not(target_arch = "wasm32"))]
fn default_file_name(scope_label: &str, format: &str) -> String {
    let cleaned: String = scope_label
        .chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = cleaned.trim();
    format!(
        "{}.{}",
        if name.is_empty() { "export" } else { name },
        format_extension(format)
    )
}

fn status_text(e: &AutoExport) -> String {
    let status = match e.status {
        AutoExportStatus::Error => match &e.error {
            Some(m) => tr_args(MsgId::SettingsBbtErrorMsg, &[("msg", m.as_str())]).to_string(),
            None => tr(MsgId::ChromeSyncStateError).to_string(),
        },
        AutoExportStatus::Pending => tr(MsgId::SettingsBbtWaitingExport).to_string(),
        AutoExportStatus::Running => tr(MsgId::SettingsBbtExporting).to_string(),
        AutoExportStatus::Idle | AutoExportStatus::Done => tr(MsgId::ChromeDiagUpToDate).to_string(),
    };
    let last = match &e.last_export {
        Some(t) => {
            let when: String = t.replace('T', " ").trim_end_matches('Z').chars().take(16).collect();
            tr_args(MsgId::SettingsBbtLastExport, &[("when", when.as_str())]).to_string()
        }
        None => tr(MsgId::SettingsBbtNotExportedYet).to_string(),
    };
    let count = e
        .count
        .map(|n| {
            let n_s = n.to_string();
            tr_plural(
                MsgId::SettingsBbtItemCountSuffix,
                n as u64,
                &[("n", n_s.as_str())],
            )
            .to_string()
        })
        .unwrap_or_default();
    format!("{status}{last}{count}")
}

fn auto_exports_row(
    ui: &BbtSettingsUi,
    meta: &'static SettingMeta,
    last: bool,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let state = ui.state.clone();
    let exports = state.read(cx).bbt_auto_exports();
    let collections = state.read(cx).collections.clone();

    let mut col = div().flex().flex_col().gap(px(10.)).w_full();
    if exports.is_empty() {
        col = col.child(note_line(
            tr(MsgId::SettingsBbtNoAutoExports).to_string(),
            theme.muted_foreground,
            theme,
        ));
    }
    for e in &exports {
        let id = e.id;
        let trigger = if e.trigger == "idle" {
            tr(MsgId::SettingsBbtWhenIdle)
        } else {
            tr(MsgId::SettingsBbtOnChange)
        };
        let is_bib = matches!(
            e.format,
            BbtExportFormat::BetterBibtex | BbtExportFormat::BetterBiblatex
        );
        let bidirectional = is_bib && e.options.bidirectional;
        let st_run = state.clone();
        let st_remove = state.clone();
        let st_bidir = state.clone();
        let failed = e.status == AutoExportStatus::Error;
        let mut actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(
                button(
                    SharedString::from(format!("settings-bbt-export-{id}")),
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsBbtExportNow),
                    None,
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    st_run.update(cx, |s, cx| s.bbt_run_auto_export(id, cx));
                }),
            )
            .child(
                button(
                    SharedString::from(format!("settings-bbt-remove-{id}")),
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonRemove),
                    None,
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    st_remove.update(cx, |s, cx| s.bbt_remove_auto_export(id, cx));
                }),
            );
        if is_bib {
            actions = actions.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(4.))
                    .child(
                        toggle_switch(
                            SharedString::from(format!("settings-bbt-bidir-{id}")),
                            bidirectional,
                            theme,
                        )
                        .on_click(move |_ev, _window, cx| {
                            st_bidir.update(cx, |s, cx| {
                                s.toggle_auto_export_bidirectional(id, !bidirectional, cx);
                            });
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsBbtTwoWaySync)),
                    ),
            );
        }
        col = col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .w_full()
                .pb(px(8.))
                .border_b_1()
                .border_color(theme.border_soft)
                .child(
                    div()
                        .text_size(px(13. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(e.path.clone()),
                )
                .child(note_line(
                    format!(
                        "{} \u{b7} {} \u{b7} {trigger}{}",
                        format_label(e.format.as_str()),
                        e.scope_name,
                        if bidirectional {
                            tr(MsgId::SettingsBbtTwoWaySyncSuffix)
                        } else {
                            SharedString::new_static("")
                        }
                    ),
                    theme.muted_foreground,
                    theme,
                ))
                .child(note_line(
                    status_text(e),
                    if failed {
                        theme.destructive
                    } else {
                        theme.muted_foreground
                    },
                    theme,
                ))
                .child(actions),
        );
    }

    // ---- the form
    let scope_label = match &ui.add_scope {
        None => tr(MsgId::ChatWholeLibrary).to_string(),
        Some(k) => collections
            .iter()
            .find(|c| &c.key == k)
            .map(|c| collection_label(&collections, c))
            .unwrap_or_else(|| tr(MsgId::ChatWholeLibrary).to_string()),
    };
    let format_toggle = cx.entity();
    let format_close = cx.entity();
    let format_dd = choice_dropdown_str(
        "settings-bbt-add-format",
        170.,
        ui.add_format,
        FORMAT_OPTIONS,
        ui.open_dropdown == Some("add_format"),
        theme,
        move |_window, cx| {
            format_toggle.update(cx, |this, cx| {
                this.bbt.open_dropdown = if this.bbt.open_dropdown == Some("add_format") {
                    None
                } else {
                    Some("add_format")
                };
                cx.notify();
            });
        },
        move |value: &'static str, _window: &mut Window, cx: &mut App| {
            format_close.update(cx, |this, cx| {
                this.bbt.add_format = value;
                this.bbt.open_dropdown = None;
                cx.notify();
            });
        },
    );
    let scope_dd = scope_dropdown(ui, &collections, &scope_label, theme, cx);
    let st_trigger = cx.entity();
    let lbl_on_change = tr(MsgId::SettingsBbtOnChange);
    let lbl_when_idle = tr(MsgId::SettingsBbtWhenIdle);
    let trigger_seg = segmented(
        "settings-bbt-add-trigger",
        ui.add_idle,
        &[
            (false, lbl_on_change.as_ref()),
            (true, lbl_when_idle.as_ref()),
        ],
        theme,
        move |idle, _window, cx| {
            st_trigger.update(cx, |this, cx| {
                this.bbt.add_idle = idle;
                cx.notify();
            });
        },
    );
    let path_text = ui.path_input.read(cx).text().trim().to_owned();
    let can_add = !path_text.is_empty();

    let mut path_row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(div().flex_1().min_w_0().child(ui.path_input.clone()));
    #[cfg(not(target_arch = "wasm32"))]
    {
        let default_name = default_file_name(&scope_label, ui.add_format);
        path_row = path_row.child(
            button(
                "settings-bbt-choose-folder",
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsBbtChooseFolder),
                None,
                ButtonVariant::Outline,
                28.,
                theme,
            )
            .on_click(cx.listener(move |_this, _ev, _window, cx| {
                let name = default_name.clone();
                let rx = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::SettingsBbtExportIntoFolder)),
                });
                cx.spawn(async move |this: WeakEntity<SettingsView>, cx: &mut AsyncApp| {
                    if let Ok(Ok(Some(paths))) = rx.await
                        && let Some(dir) = paths.into_iter().next()
                    {
                        let full: PathBuf = dir.join(&name);
                        let text = full.to_string_lossy().into_owned();
                        let _ = this.update(cx, |view, cx| {
                            view.bbt.path_input.update(cx, |inp, cx| inp.set_text(text, cx));
                            cx.notify();
                        });
                    }
                })
                .detach();
            })),
        );
    }
    path_row = path_row.child(
        button(
            "settings-bbt-add-export",
            zn_ui_theme::tr(zn_i18n::MsgId::CommonAdd),
            None,
            if can_add {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Outline
            },
            28.,
            theme,
        )
        .on_click(cx.listener(|this, _ev, _window, cx| this.bbt.add_export(cx))),
    );

    let add_is_bib = matches!(ui.add_format, "betterbibtex" | "betterbiblatex");
    let mut form_controls = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(format_dd)
        .child(scope_dd)
        .child(trigger_seg);
    if add_is_bib {
        let st_add_bidir = cx.entity();
        form_controls = form_controls.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .child(
                    toggle_switch(
                        "settings-bbt-add-bidirectional",
                        ui.add_bidirectional,
                        theme,
                    )
                    .on_click(move |_ev, _window, cx| {
                        st_add_bidir.update(cx, |this, cx| {
                            this.bbt.add_bidirectional = !this.bbt.add_bidirectional;
                            cx.notify();
                        });
                    }),
                )
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsBbtTwoWaySync)),
                ),
        );
    }

    col = col.child(
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pt(px(4.))
            .child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsBbtAddAutoExport)),
            )
            .child(form_controls)
            .child(path_row),
    );
    setting_row_block(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, col.into_any_element(), theme)
}

/// A drop-down of "Whole library" and the library's collections (their keys are not fixed text,
/// so the shared string drop-down does not fit).
fn scope_dropdown(
    ui: &BbtSettingsUi,
    collections: &[Collection],
    current_label: &str,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let open = ui.open_dropdown == Some("add_scope");
    let toggle = cx.entity();
    let hover_bg = with_alpha(theme.accent, 0.55);
    let trigger = div()
        .id("settings-bbt-add-scope")
        .flex()
        .flex_row()
        .h(px(theme.fixed_height(28.)))
        .w(px(220.))
        .items_center()
        .justify_between()
        .gap(px(8.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(if open { theme.ring } else { theme.input })
        .bg(theme.background)
        .px(px(8.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_ev, _window, cx| {
            toggle.update(cx, |this, cx| {
                this.bbt.open_dropdown = if this.bbt.open_dropdown == Some("add_scope") {
                    None
                } else {
                    Some("add_scope")
                };
                cx.notify();
            });
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(13. * theme.scale))
                .text_color(theme.foreground)
                .child(current_label.to_owned()),
        )
        .child(icon("chevrons-up-down", 14., theme.muted_foreground));
    let mut wrapper = div().relative().flex().flex_col().child(trigger);
    if open {
        let mut menu = div()
            .w(px(280.))
            .max_h(px(240.))
            .id("settings-bbt-add-scope-menu")
            .occlude()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(1.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .p(px(4.))
            .shadow(theme.raised_shadow());
        let mut options: Vec<(Option<String>, String)> =
            vec![(None, tr(MsgId::ChatWholeLibrary).to_string())];
        let mut labelled: Vec<(String, String)> = collections
            .iter()
            .map(|c| (c.key.clone(), collection_label(collections, c)))
            .collect();
        labelled.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
        options.extend(labelled.into_iter().map(|(k, l)| (Some(k), l)));
        for (idx, (key, label)) in options.into_iter().enumerate() {
            let active = key == ui.add_scope;
            let pick = cx.entity();
            let hover = theme.accent;
            menu = menu.child(
                div()
                    .id(SharedString::from(format!("settings-bbt-add-scope-opt-{idx}")))
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(theme.radius_md))
                    .px(px(8.))
                    .py(px(5.))
                    .cursor_pointer()
                    .when_active(active, theme)
                    .hover(move |s| s.bg(hover))
                    .on_click(move |_ev, _window, cx| {
                        let key = key.clone();
                        pick.update(cx, |this, cx| {
                            this.bbt.add_scope = key;
                            this.bbt.open_dropdown = None;
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.popover_foreground)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }
        wrapper = wrapper.child(
            div()
                .absolute()
                .top(px(32.))
                .left_0()
                .child(deferred(
                    anchored()
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(px(8.))
                        .child(menu),
                )),
        );
    }
    wrapper.into_any_element()
}

/// Highlight for the chosen row of a drop-down.
trait ActiveRow: Sized {
    fn when_active(self, active: bool, theme: &ThemeTokens) -> Self;
}

impl ActiveRow for gpui::Stateful<Div> {
    fn when_active(self, active: bool, theme: &ThemeTokens) -> Self {
        if active { self.bg(theme.accent) } else { self }
    }
}
