//! Renders individual settings rows grouped by settings section.

#[cfg(not(target_arch = "wasm32"))]
use zn_ui_state::BaseDirMode;
use zn_engine_ctl::ai_skill::AiSkill;
use zn_engine_ctl::terminal_command::TerminalCommand;
use zn_ui_state::{CardDensity, CardTileMode, ItemSection, PdfOpenWith, SidebarSection, SyncConflictChoice};
use zn_ui_state::item_sections::SectionDestination;

use crate::controls::{choice_dropdown, choice_dropdown_list, choice_dropdown_str, setting_row_block};

use super::*;

/// The sections of the left sidebar in their order, with buttons that move each one.
fn sidebar_order_rows(
    state: Entity<AppState>,
    order: &[SidebarSection],
    theme: &ThemeTokens,
) -> Div {
    let mut rows = div().flex().flex_col().w_full().max_w(px(560.));
    for (place, section) in order.iter().copied().enumerate() {
        let mover = |name: &str, label: SharedString, icon: &'static str, target: Option<SidebarSection>| {
            let id = format!("settings-sidebar-{name}-{}", section.id());
            let selector = id.clone();
            let control = button(SharedString::from(id), label, Some(icon), ButtonVariant::Ghost, 26., theme)
                .debug_selector(move || selector);
            let state = state.clone();
            match target {
                Some(target) => control.on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.move_sidebar_section(section, target, cx));
                }),
                None => control.opacity(0.4),
            }
        };
        let above = place.checked_sub(1).map(|i| order[i]);
        let below = order.get(place + 1).copied();
        let section_label = match section {
            SidebarSection::Library => tr(MsgId::SidebarLibrary),
            SidebarSection::Collections => tr(MsgId::SidebarCollections),
            SidebarSection::SavedSearches => tr(MsgId::SidebarSavedSearches),
            SidebarSection::GroupLibraries => tr(MsgId::SidebarGroupLibraries),
        };
        rows = rows.child(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .py(px(4.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13. * theme.scale))
                        .text_color(theme.foreground)
                        .truncate()
                        .child(section_label),
                )
                .child(mover("up", tr(MsgId::SettingsBtnUp), "chevron-up", above))
                .child(mover("down", tr(MsgId::SettingsBtnDown), "chevron-down", below)),
        );
    }
    rows
}

/// The command that opens the citation picker, with a button that copies it.
#[cfg(not(target_arch = "wasm32"))]
fn cite_picker_command_row(theme: &ThemeTokens) -> Div {
    let command = SharedString::from(zn_ui_state::cite_picker_command());
    let shown = command.clone();
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.muted)
        .px(px(8.))
        .py(px(5.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(theme.font_mono.clone())
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.foreground)
                .child(shown),
        )
        .child(
            button(
                "settings-cite-picker-command-copy",
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpCopyCommand),
                Some("copy"),
                ButtonVariant::Outline,
                24.,
                theme,
            )
            .debug_selector(|| "settings-cite-picker-command-copy".into())
            .on_click(move |_ev, _window, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(command.to_string()));
            }),
        )
}

/// Adds or removes the `zinc` command. A copy of Zinc without one, such as a build from source,
/// says so.
fn terminal_command_control(
    command: TerminalCommand,
    busy: bool,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
) -> AnyElement {
    let (badge, tone) = match command {
        TerminalCommand::On => (tr(MsgId::FirstRunBadgeOn), BadgeTone::Success),
        TerminalCommand::Off => (tr(MsgId::CommonOff), BadgeTone::Muted),
        TerminalCommand::Unavailable if cfg!(target_arch = "wasm32") => {
            (tr(MsgId::SettingsStatusDesktopOnly), BadgeTone::Muted)
        }
        TerminalCommand::Unavailable => (tr(MsgId::SettingsNotInThisCopy), BadgeTone::Muted),
    };
    let control = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(status_badge(badge, tone, theme));
    #[cfg(not(target_arch = "wasm32"))]
    if command != TerminalCommand::Unavailable {
        let on = command == TerminalCommand::On;
        let state = state.clone();
        return control
            .child(
                button(
                    "settings-terminal-command",
                    if on {
                        tr(MsgId::SettingsRemoveCommand)
                    } else {
                        tr(MsgId::SettingsAddCommand)
                    },
                    Some(if on { "trash-2" } else { "plus" }),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .debug_selector(|| "settings-terminal-command".into())
                .when(busy, |d| d.opacity(0.55))
                .on_click(move |_, _, cx| {
                    state.update(cx, |st, cx| st.set_terminal_command(!on, cx));
                }),
            )
            .into_any_element();
    }
    let _ = (busy, state);
    control.into_any_element()
}

/// Adds or removes the Zinc skill file for AI assistants. A copy of Zinc without a `zinc` command
/// says so; the web edition shows "Desktop only".
fn ai_skill_control(
    skill: AiSkill,
    busy: bool,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
) -> AnyElement {
    let (badge, tone) = match skill {
        AiSkill::On => (tr(MsgId::FirstRunBadgeOn), BadgeTone::Success),
        AiSkill::Off => (tr(MsgId::CommonOff), BadgeTone::Muted),
        AiSkill::Unavailable if cfg!(target_arch = "wasm32") => {
            (tr(MsgId::SettingsStatusDesktopOnly), BadgeTone::Muted)
        }
        AiSkill::Unavailable => (tr(MsgId::SettingsNotInThisCopy), BadgeTone::Muted),
    };
    let control = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(status_badge(badge, tone, theme));
    #[cfg(not(target_arch = "wasm32"))]
    if skill != AiSkill::Unavailable {
        let on = skill == AiSkill::On;
        let state = state.clone();
        return control
            .child(
                button(
                    "settings-ai-skill",
                    if on {
                        tr(MsgId::SettingsRemoveSkill)
                    } else {
                        tr(MsgId::SettingsAddSkill)
                    },
                    Some(if on { "trash-2" } else { "plus" }),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .debug_selector(|| "settings-ai-skill".into())
                .when(busy, |d| d.opacity(0.55))
                .on_click(move |_, _, cx| {
                    state.update(cx, |st, cx| st.set_ai_skill(!on, cx));
                }),
            )
            .into_any_element();
    }
    let _ = (busy, state);
    control.into_any_element()
}

fn empty_setting_row(meta: &'static SettingMeta, last: bool, theme: &ThemeTokens) -> Div {
    setting_row(
        localized_setting_label(meta).as_ref(),
        localized_setting_description(meta).as_deref(),
        last,
        div().into_any_element(),
        theme,
    )
}

impl SettingsView {
    pub(super) fn render_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = self.state.clone();

        match meta.id {
            #[cfg(not(target_arch = "wasm32"))]
            "files.index_pdf_pages" | "files.index_characters" | "files.index_maintenance" => {
                self.fulltext_settings.render_row(meta, last, theme, cx)
            }
            #[cfg(not(target_arch = "wasm32"))]
            id if id.starts_with("fulltext.") => self.fulltext.render_row(meta, last, theme, cx),
            id if id.starts_with("bbt.") => {
                crate::bbt_section::render_row(&self.bbt, meta, last, theme, cx)
            }
            id if id.starts_with("read_aloud.") => {
                crate::read_aloud_section::render_row(&self.read_aloud, meta, last, theme, cx)
            }
            id if id.starts_with("about.") => self.about.render_row(meta, last, theme, state, cx),
            "ai.plugin_tools" => crate::plugin_tools_section::render_row(
                &snap.plugins,
                snap.ai_chat_enabled,
                snap.other_ai_apps,
                &state,
                meta,
                last,
                theme,
            ),
            "ai.search_by_meaning" => self.render_search_by_meaning(meta, snap, theme),
            id if id.starts_with("appearance.") => {
                self.render_appearance_setting_row(meta, last, snap, theme, state, cx)
            }
            id if id.starts_with("general.") => {
                self.render_general_setting_row(meta, last, snap, theme, state, cx)
            }
            id if id.starts_with("sidebars.")
                || id.starts_with("layout.")
                || id.starts_with("reader.") =>
            {
                self.render_layout_and_reader_setting_row(meta, last, snap, theme, state, cx)
            }
            id if id.starts_with("cite.") => {
                self.render_cite_setting_row(meta, last, snap, theme, state, cx)
            }
            id if id.starts_with("sync.") => {
                self.render_sync_setting_row(meta, last, snap, theme, state, cx)
            }
            id if id.starts_with("files.") => {
                self.render_files_setting_row(meta, last, snap, theme, state, cx)
            }
            id if id.starts_with("plugins.")
                || id.starts_with("integrations.")
                || id.starts_with("shortcuts.") =>
            {
                self.render_plugins_and_integrations_setting_row(meta, last, snap, theme, state, cx)
            }
            id if id.starts_with("updates.") => {
                self.render_updates_setting_row(meta, last, theme, state, cx)
            }
            id if id.starts_with("advanced.") || id.starts_with("experimental.") => {
                self.render_advanced_setting_row(meta, last, snap, theme, state, cx)
            }
            _ => empty_setting_row(meta, last, theme),
        }
    }

    fn render_appearance_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let row_label = localized_setting_label(meta);
        let row_desc = localized_setting_description(meta);
        let row_label_str = row_label.as_ref();
        let row_desc_str = row_desc.as_deref();
        match meta.id {
            // ======================== APPEARANCE ========================
            "appearance.language" => {
                let is_open = self.open_dropdown == Some("ui_locale");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let langs = zn_i18n::available_languages(false);
                let system_label = tr(MsgId::SettingsLanguageSystem);
                let mut options: Vec<(usize, SharedString, Option<SharedString>)> =
                    Vec::with_capacity(langs.len() + 1);
                options.push((0, system_label.clone(), None));
                for (i, lang) in langs.iter().enumerate() {
                    let (label, hint) = format_language_dropdown_option(lang, &langs);
                    options.push((i + 1, label, hint));
                }
                let active_info = zn_i18n::active_language_info();
                let active_idx = language_dropdown_active_index(
                    snap.ui_locale.as_deref(),
                    &langs,
                    &active_info,
                );
                let current_label = options
                    .get(active_idx)
                    .map(|(_, l, _)| l.clone())
                    .unwrap_or_else(|| SharedString::from(active_info.native_name.clone()));
                let locale_tags: Vec<String> =
                    std::iter::once(zn_i18n::SYSTEM_LOCALE_PREF.to_owned())
                        .chain(langs.iter().map(zn_i18n::LanguageInfo::selector))
                        .collect();
                let dd = choice_dropdown_list(
                    "settings-ui-locale-dd",
                    220.,
                    current_label,
                    &options,
                    Some(active_idx),
                    is_open,
                    theme,
                    move |_window, cx| {
                        view_toggle.update(cx, |this, cx| this.toggle_dropdown("ui_locale", cx));
                    },
                    move |idx, _window, cx| {
                        let chosen = locale_tags.get(idx).cloned();
                        state.update(cx, |s, cx| s.set_ui_locale(chosen, cx));
                        view_close.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                );
                let ctrl = if active_info.review_status == zn_i18n::ReviewStatus::MachineTranslated
                {
                    div()
                        .flex()
                        .flex_col()
                        .items_end_dir(theme.dir)
                        .gap(px(4.))
                        .child(dd)
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .text_end(theme.dir)
                                .child(tr(MsgId::SettingsLanguageMachineNote)),
                        )
                        .into_any_element()
                } else {
                    dd.into_any_element()
                };
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.mode" => {
                let l_light = tr(MsgId::MenuThemeLight);
                let l_dark = tr(MsgId::MenuThemeDark);
                let l_system = tr(MsgId::MenuThemeSystem);
                let ctrl = segmented(
                    "settings-theme-mode",
                    snap.theme_mode,
                    &[
                        (ThemeMode::Light, l_light.as_ref()),
                        (ThemeMode::Dark, l_dark.as_ref()),
                        (ThemeMode::System, l_system.as_ref()),
                    ],
                    theme,
                    move |mode, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.theme_mode = mode;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.palette" => {
                let ctrl = self
                    .render_palette_picker(snap, theme, cx)
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.scheme" => {
                let ctrl = self
                    .render_scheme_picker(snap, theme, cx)
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.font" => {
                let ctrl = self.render_font_picker(snap, theme, cx).into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.title_font" => {
                let is_open = self.open_dropdown == Some("title_font");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let l_def = tr(MsgId::ChromeDefault);
                let l_same = tr(MsgId::SettingsChoiceSameAsInterface);
                let l_serif = tr(MsgId::SettingsChoiceEditorialSerif);
                let ctrl = choice_dropdown(
                    "settings-title-font-dd",
                    210.,
                    snap.title_font,
                    &[
                        (
                            TitleFontChoice::Manrope,
                            TitleFontChoice::Manrope.label(),
                            Some(l_def.as_ref()),
                        ),
                        (
                            TitleFontChoice::MatchUi,
                            TitleFontChoice::MatchUi.label(),
                            Some(l_same.as_ref()),
                        ),
                        (
                            TitleFontChoice::SourceSerif4,
                            TitleFontChoice::SourceSerif4.label(),
                            Some(l_serif.as_ref()),
                        ),
                        (TitleFontChoice::Inter, TitleFontChoice::Inter.label(), None),
                        (TitleFontChoice::Plex, TitleFontChoice::Plex.label(), None),
                    ],
                    is_open,
                    theme,
                    move |_window, cx| {
                        view_toggle.update(cx, |this, cx| this.toggle_dropdown("title_font", cx));
                    },
                    move |choice, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.title_font = choice;
                            s.apply_theme(cx);
                        });
                        view_close.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.size" => {
                let current_sz = (snap.base_font_size.round() as u32).clamp(12, 20);
                let ctrl = segmented(
                    "settings-text-size",
                    current_sz,
                    TEXT_SIZE_OPTIONS,
                    theme,
                    move |sz, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.base_font_size = sz as f32;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.card_surface" => {
                let l_quiet = tr(MsgId::SettingsChoiceQuiet);
                let l_outlined = tr(MsgId::SettingsChoiceOutlined);
                let l_elevated = tr(MsgId::SettingsChoiceElevated);
                let ctrl = segmented(
                    "settings-card-surface",
                    snap.card_surface,
                    &[
                        (CardSurfaceStyle::Quiet, l_quiet.as_ref()),
                        (CardSurfaceStyle::Outlined, l_outlined.as_ref()),
                        (CardSurfaceStyle::Elevated, l_elevated.as_ref()),
                    ],
                    theme,
                    move |style, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.card_surface = style;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.section_header" => {
                let l_neutral = tr(MsgId::SettingsChoiceNeutral);
                let l_tinted = tr(MsgId::SettingsChoiceTinted);
                let ctrl = segmented(
                    "settings-section-header",
                    snap.section_header,
                    &[
                        (SectionHeaderStyle::Neutral, l_neutral.as_ref()),
                        (SectionHeaderStyle::Tinted, l_tinted.as_ref()),
                    ],
                    theme,
                    move |style, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.section_header = style;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.item_header" => {
                let l_tinted = tr(MsgId::SettingsChoiceTinted);
                let l_neutral = tr(MsgId::SettingsChoiceNeutral);
                let l_plain = tr(MsgId::SettingsChoiceTransparent);
                let ctrl = segmented(
                    "settings-item-header",
                    snap.item_header_style,
                    &[
                        (ItemHeaderStyle::Tinted, l_tinted.as_ref()),
                        (ItemHeaderStyle::Neutral, l_neutral.as_ref()),
                        (ItemHeaderStyle::Transparent, l_plain.as_ref()),
                    ],
                    theme,
                    move |style, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.item_header_style = style;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.journal_color" => {
                let ctrl = self
                    .render_journal_color_picker(snap, theme, cx)
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.contrast" => {
                let l_std = tr(MsgId::SettingsChoiceStandard);
                let l_high = tr(MsgId::SettingsChoiceHigh);
                let ctrl = segmented(
                    "settings-contrast",
                    snap.contrast_level,
                    &[
                        (ContrastLevel::Standard, l_std.as_ref()),
                        (ContrastLevel::High, l_high.as_ref()),
                    ],
                    theme,
                    move |level, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.contrast_level = level;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.corners" => {
                let l_rounded = tr(MsgId::SettingsChoiceRounded);
                let l_subtle = tr(MsgId::SettingsChoiceSubtle);
                let l_sharp = tr(MsgId::SettingsChoiceSharp);
                let ctrl = segmented(
                    "settings-corners",
                    snap.corner_style,
                    &[
                        (CornerStyle::Rounded, l_rounded.as_ref()),
                        (CornerStyle::Subtle, l_subtle.as_ref()),
                        (CornerStyle::Sharp, l_sharp.as_ref()),
                    ],
                    theme,
                    move |style, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.corner_style = style;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.custom_theme" => {
                let ctrl = self
                    .render_custom_theme_section(snap, theme, cx)
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.elastic_scrolling" => {
                let ctrl = toggle_switch(
                    "settings-elastic-scrolling",
                    snap.elastic_scrolling,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.elastic_scrolling = !s.elastic_scrolling;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.pointer_glow" => {
                let ctrl = toggle_switch("settings-pointer-glow", snap.pointer_glow, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| s.set_pointer_glow(!s.pointer_glow, cx));
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.touchpad_scroll_scale" => {
                // A value typed into the settings file shows as the nearest choice.
                let current = TOUCHPAD_SCROLL_OPTIONS
                    .iter()
                    .map(|(scale, _)| *scale)
                    .min_by(|a, b| {
                        let away = |scale: &f32| (scale - snap.touchpad_scroll_scale).abs();
                        away(a).total_cmp(&away(b))
                    })
                    .unwrap_or(gpui::DEFAULT_TOUCHPAD_SCROLL_SCALE);
                let ctrl = segmented(
                    "settings-touchpad-scroll",
                    current,
                    TOUCHPAD_SCROLL_OPTIONS,
                    theme,
                    move |scale, _window, cx| {
                        state.update(cx, |s, cx| s.set_touchpad_scroll_scale(scale, cx));
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "appearance.reset" => {
                let ctrl = button(
                    "settings-appearance-reset",
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonReset),
                    None,
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.reset_appearance(cx);
                }))
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            _ => empty_setting_row(meta, last, theme),
        }
    }

    fn render_general_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let row_label = localized_setting_label(meta);
        let row_desc = localized_setting_description(meta);
        let row_label_str = row_label.as_ref();
        let row_desc_str = row_desc.as_deref();
        match meta.id {
            // ======================== GENERAL ========================
            "general.sidebar" => {
                let ctrl = toggle_switch("settings-general-sidebar", snap.left_open, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.left_open = !s.left_open;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.item_pane" => {
                let ctrl = toggle_switch("settings-general-item-pane", snap.right_open, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.right_open = !s.right_open;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.menubar" => {
                let ctrl = toggle_switch("settings-general-menubar", snap.show_menubar, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_menubar = !s.show_menubar;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.reopen_tabs" => {
                let ctrl = toggle_switch("settings-general-reopen-tabs", snap.reopen_tabs, theme)
                    .debug_selector(|| "settings-general-reopen-tabs".into())
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.reopen_tabs = !s.reopen_tabs;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.custom_titlebar" => {
                let ctrl = toggle_switch(
                    "settings-general-custom-titlebar",
                    snap.custom_titlebar,
                    theme,
                )
                .debug_selector(|| "settings-general-custom-titlebar".into())
                .on_click(move |_ev, window, cx| {
                    let next = state.update(cx, |s, cx| {
                        s.custom_titlebar = !s.custom_titlebar;
                        #[cfg(target_os = "linux")]
                        {
                            s.active_custom_titlebar = s.custom_titlebar;
                        }
                        s.save_prefs_now();
                        #[cfg(not(any(target_os = "linux", target_arch = "wasm32")))]
                        {
                            s.toast(
                                tr(MsgId::SettingsTitlebarSavedTitle),
                                Some(tr(MsgId::SettingsTitlebarSavedBody).to_string()),
                                ToastKind::Info,
                                cx,
                            );
                        }
                        cx.notify();
                        s.custom_titlebar
                    });
                    #[cfg(target_os = "linux")]
                    {
                        window.request_decorations(if next {
                            gpui::WindowDecorations::Client
                        } else {
                            gpui::WindowDecorations::Server
                        });
                        let has_csd = zn_ui_theme::client_decorations(window).is_some();
                        if !next && has_csd {
                            state.update(cx, |s, cx| {
                                s.toast(
                                    tr(MsgId::SettingsTitlebarWaylandTitle),
                                    Some(tr(MsgId::SettingsTitlebarWaylandBody).to_string()),
                                    ToastKind::Info,
                                    cx,
                                );
                            });
                        } else if next && !has_csd {
                            state.update(cx, |s, cx| {
                                s.toast(
                                    tr(MsgId::SettingsTitlebarX11Title),
                                    Some(tr(MsgId::SettingsTitlebarX11Body).to_string()),
                                    ToastKind::Info,
                                    cx,
                                );
                            });
                        }
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        let _ = (window, next);
                    }
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.quick_search" => {
                let is_open = self.open_dropdown == Some("quick_search");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let l_tcy = tr(MsgId::ToolbarSearchTitleCreatorYear);
                let d_tcy = tr(MsgId::SettingsSearchDescFastest);
                let l_all = tr(MsgId::ToolbarSearchAllFields);
                let d_all = tr(MsgId::SettingsSearchDescMetadata);
                let l_ev = tr(MsgId::ToolbarSearchEverything);
                let d_ev = tr(MsgId::SettingsSearchDescNotes);
                let l_ft = tr(MsgId::ListCompactFulltext);
                let d_ft = tr(MsgId::SettingsSearchDescPdf);
                let l_sem = tr(MsgId::ToolbarSearchSemantic);
                let d_sem = tr(MsgId::SettingsSearchDescMeaning);
                let ctrl = choice_dropdown(
                    "settings-quick-search-dd",
                    220.,
                    snap.qmode,
                    &[
                        (
                            QuickSearchMode::TitleCreatorYear,
                            l_tcy.as_ref(),
                            Some(d_tcy.as_ref()),
                        ),
                        (
                            QuickSearchMode::Fields,
                            l_all.as_ref(),
                            Some(d_all.as_ref()),
                        ),
                        (
                            QuickSearchMode::Everything,
                            l_ev.as_ref(),
                            Some(d_ev.as_ref()),
                        ),
                        (
                            QuickSearchMode::Fulltext,
                            l_ft.as_ref(),
                            Some(d_ft.as_ref()),
                        ),
                        (
                            QuickSearchMode::Semantic,
                            l_sem.as_ref(),
                            Some(d_sem.as_ref()),
                        ),
                    ],
                    is_open,
                    theme,
                    move |_window, cx| {
                        view_toggle.update(cx, |this, cx| this.toggle_dropdown("quick_search", cx));
                    },
                    move |mode, _window, cx| {
                        state.update(cx, |s, cx| s.set_qmode(mode, cx));
                        view_close.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.view_mode" => {
                let l_cards = tr(MsgId::SettingsViewCards);
                let l_table = tr(MsgId::ChatWidgetTabTable);
                let ctrl = segmented(
                    "settings-view-mode",
                    snap.view_mode,
                    &[
                        (ViewMode::Cards, l_cards.as_ref()),
                        (ViewMode::Table, l_table.as_ref()),
                    ],
                    theme,
                    move |vm, _window, cx| {
                        state.update(cx, |s, cx| s.set_view_mode(vm, cx));
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.group_by" => {
                let is_open = self.open_dropdown == Some("group_by");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let g_none = tr(MsgId::SettingsGroupNoGrouping);
                let g_year = tr(MsgId::ColYear);
                let g_type = tr(MsgId::GroupByItemType);
                let g_pub = tr(MsgId::ColPublication);
                let g_auth = tr(MsgId::GroupByAuthor);
                let g_added = tr(MsgId::GroupByDateAdded);
                let g_mod = tr(MsgId::GroupByDateModified);
                let g_pdf = tr(MsgId::GroupByHasPdf);
                let g_lang = tr(MsgId::SettingsLanguageLabel);
                let g_publisher = tr(MsgId::ColPublisher);
                let ctrl = choice_dropdown(
                    "settings-group-by-dd",
                    190.,
                    snap.group_by,
                    &[
                        (GroupBy::None, g_none.as_ref(), None),
                        (GroupBy::Year, g_year.as_ref(), None),
                        (GroupBy::ItemType, g_type.as_ref(), None),
                        (GroupBy::Publication, g_pub.as_ref(), None),
                        (GroupBy::FirstAuthor, g_auth.as_ref(), None),
                        (GroupBy::DateAdded, g_added.as_ref(), None),
                        (GroupBy::DateModified, g_mod.as_ref(), None),
                        (GroupBy::HasPdf, g_pdf.as_ref(), None),
                        (GroupBy::Language, g_lang.as_ref(), None),
                        (GroupBy::Publisher, g_publisher.as_ref(), None),
                    ],
                    is_open,
                    theme,
                    move |_window, cx| {
                        view_toggle.update(cx, |this, cx| this.toggle_dropdown("group_by", cx));
                    },
                    move |g, _window, cx| {
                        state.update(cx, |s, cx| s.set_group_by(g, cx));
                        view_close.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.unread_dots" => {
                let ctrl = toggle_switch("settings-unread-dots", snap.cards.show_unread, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_unread_dots = !s.show_unread_dots;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.ask_before_trash" => {
                let ctrl = toggle_switch("settings-ask-before-trash", snap.ask_before_trash, theme)
                    .debug_selector(|| "settings-ask-before-trash".into())
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.ask_before_trash = !s.ask_before_trash;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.openurl" => {
                let draft = self.openurl_input.read(cx).text().to_owned();
                let dirty = draft.trim() != snap.openurl_resolver.trim();
                let mut row = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .max_w(px(380.))
                            .child(self.openurl_input.clone()),
                    );
                if dirty {
                    let to_commit = draft;
                    row = row.child(
                        button(
                            "settings-openurl-apply",
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonApply),
                            None,
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                this.commit_openurl(to_commit.clone(), cx);
                            },
                        )),
                    );
                }
                setting_row_block(
                    row_label_str,
                    row_desc_str,
                    last,
                    row.into_any_element(),
                    theme,
                )
            }
            "general.item_menu" => setting_row_block(
                row_label_str,
                row_desc_str,
                last,
                self.item_menu_view.clone().into_any_element(),
                theme,
            ),
            "general.locate_engines" => setting_row_block(
                row_label_str,
                row_desc_str,
                last,
                self.locate_view.clone().into_any_element(),
                theme,
            ),
            "general.auto_attach_pdfs" => {
                let ctrl = toggle_switch("settings-auto-attach-pdfs", snap.auto_attach_pdfs, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.auto_attach_pdfs = !s.auto_attach_pdfs;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.auto_tag" => {
                let ctrl = toggle_switch("settings-auto-tag", snap.auto_tag, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.auto_tag = !s.auto_tag;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.graphics_mode" => {
                let lbl_auto = GraphicsMode::Auto.label_tr();
                let lbl_cpu = GraphicsMode::Cpu.label_tr();
                let ctrl = segmented(
                    "settings-graphics-mode",
                    snap.graphics_mode,
                    &[
                        (GraphicsMode::Auto, lbl_auto.as_ref()),
                        (GraphicsMode::Cpu, lbl_cpu.as_ref()),
                    ],
                    theme,
                    move |mode, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.graphics_mode = mode;
                            s.sync_graphics_runtime();
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "general.graphics_pdf_gpu" => {
                let cpu_only = snap.graphics_mode == GraphicsMode::Cpu;
                let cpu_desc = tr(MsgId::SettingsGraphicsCpuOverridden);
                let desc = if cpu_only {
                    Some(cpu_desc.as_ref())
                } else {
                    row_desc_str
                };
                let effective = !cpu_only && snap.pdf_gpu_rendering;
                let ctrl = toggle_switch("settings-graphics-pdf-gpu", effective, theme)
                    .debug_selector(|| "settings-graphics-pdf-gpu".into())
                    .when(!cpu_only, |el| {
                        el.on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.pdf_gpu_rendering = !s.pdf_gpu_rendering;
                                s.save_prefs_now();
                                cx.notify();
                            });
                        })
                    })
                    .when(cpu_only, |el| el.opacity(0.5))
                    .into_any_element();
                setting_row(row_label_str, desc, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "general.graphics_embeddings_gpu" => {
                let cpu_only = snap.graphics_mode == GraphicsMode::Cpu;
                let cpu_desc = tr(MsgId::SettingsGraphicsCpuOverridden);
                let desc = if cpu_only {
                    Some(cpu_desc.as_ref())
                } else {
                    row_desc_str
                };
                let effective = !cpu_only && snap.embeddings_gpu;
                let ctrl = toggle_switch("settings-graphics-embeddings-gpu", effective, theme)
                    .debug_selector(|| "settings-graphics-embeddings-gpu".into())
                    .when(!cpu_only, |el| {
                        el.on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.embeddings_gpu = !s.embeddings_gpu;
                                s.sync_graphics_runtime();
                                s.save_prefs_now();
                                cx.notify();
                            });
                        })
                    })
                    .when(cpu_only, |el| el.opacity(0.5))
                    .into_any_element();
                setting_row(row_label_str, desc, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "general.graphics_onnx_gpu" => {
                let cpu_only = snap.graphics_mode == GraphicsMode::Cpu;
                let cpu_desc = tr(MsgId::SettingsGraphicsCpuOverridden);
                let desc = if cpu_only {
                    Some(cpu_desc.as_ref())
                } else {
                    row_desc_str
                };
                let effective = !cpu_only && snap.onnx_gpu;
                let ctrl = toggle_switch("settings-graphics-onnx-gpu", effective, theme)
                    .debug_selector(|| "settings-graphics-onnx-gpu".into())
                    .when(!cpu_only, |el| {
                        el.on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.onnx_gpu = !s.onnx_gpu;
                                s.sync_graphics_runtime();
                                s.save_prefs_now();
                                cx.notify();
                            });
                        })
                    })
                    .when(cpu_only, |el| el.opacity(0.5))
                    .into_any_element();
                setting_row(row_label_str, desc, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "general.proxies_enabled" => {
                let ctrl =
                    toggle_switch("settings-proxies-enabled", snap.proxy_config.enabled, theme)
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                let mut cfg = s.proxy_config().clone();
                                cfg.enabled = !cfg.enabled;
                                s.set_proxy_config(cfg, cx);
                            });
                        })
                        .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "general.proxies_auto_detect" => {
                let ctrl = toggle_switch(
                    "settings-proxies-auto-detect",
                    snap.proxy_config.auto_detect,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        let mut cfg = s.proxy_config().clone();
                        cfg.auto_detect = !cfg.auto_detect;
                        s.set_proxy_config(cfg, cx);
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "general.proxies_list" => {
                let mut col = div().flex().flex_col().gap(px(8.)).w_full();
                if snap.proxy_config.proxies.is_empty() {
                    col = col.child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(tr(MsgId::SettingsProxiesNoneYet)),
                    );
                }
                for (idx, rule) in snap.proxy_config.proxies.iter().enumerate() {
                    let sites = if rule.hosts.is_empty() {
                        tr(MsgId::SettingsProxyAnySite).to_string()
                    } else {
                        rule.hosts.join(", ")
                    };
                    col = col.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(13. * theme.scale))
                                            .text_color(theme.foreground)
                                            .child(rule.scheme.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12. * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child(tr_args(
                                                MsgId::SettingsProxyUsedFor,
                                                &[("sites", sites.as_str())],
                                            )),
                                    ),
                            )
                            .child(
                                button(
                                    SharedString::from(format!("settings-proxy-remove-{idx}")),
                                    zn_ui_theme::tr(zn_i18n::MsgId::CommonRemove),
                                    None,
                                    ButtonVariant::Outline,
                                    28.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    move |this, _ev, _window, cx| {
                                        this.remove_proxy_rule(idx, cx);
                                    },
                                )),
                            ),
                    );
                }
                let draft = self.proxy_input.read(cx).text().to_owned();
                let to_commit = draft.clone();
                col = col
                    .child(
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
                                    .min_w(px(180.))
                                    .max_w(px(380.))
                                    .child(self.proxy_input.clone()),
                            )
                            .child(
                                button(
                                    "settings-proxy-add",
                                    zn_ui_theme::tr(zn_i18n::MsgId::CommonAdd),
                                    None,
                                    ButtonVariant::Outline,
                                    28.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    move |this, _ev, _window, cx| {
                                        this.commit_proxy_rule(to_commit.clone(), cx);
                                    },
                                )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(tr(MsgId::SettingsProxyPatternHint)),
                    );
                setting_row_block(
                    row_label_str,
                    row_desc_str,
                    last,
                    col.into_any_element(),
                    theme,
                )
            }
            // ======================== NOTE EDITOR ========================
            "general.native_note_editor" => {
                let ctrl = toggle_switch(
                    "settings-native-note-editor",
                    snap.native_note_editor,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.native_note_editor = !s.native_note_editor;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            _ => empty_setting_row(meta, last, theme),
        }
    }

    fn render_layout_and_reader_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let row_label = localized_setting_label(meta);
        let row_desc = localized_setting_description(meta);
        let row_label_str = row_label.as_ref();
        let row_desc_str = row_desc.as_deref();
        match meta.id {
            // ======================== SIDEBARS ========================
            "sidebars.library" => {
                let ctrl =
                    toggle_switch("settings-sidebar-library", snap.library_section_open, theme)
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.library_section_open = !s.library_section_open;
                                s.save_prefs_now();
                                cx.notify();
                            });
                        })
                        .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "sidebars.collections" => {
                let ctrl = toggle_switch(
                    "settings-sidebar-collections",
                    snap.collections_section_open,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.collections_section_open = !s.collections_section_open;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "sidebars.tags" => {
                let ctrl = toggle_switch("settings-sidebar-tags", snap.tags_section_open, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            let next = !s.tags_section_open;
                            s.set_tags_section_open(next, cx);
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "sidebars.auto_tags" => {
                let ctrl = toggle_switch("settings-sidebar-auto-tags", snap.show_auto_tags, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_auto_tags = !s.show_auto_tags;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "sidebars.order" => setting_row_block(
                row_label_str,
                row_desc_str,
                last,
                sidebar_order_rows(state, &snap.sidebar_section_order, theme).into_any_element(),
                theme,
            ),
            "sidebars.reset" => {
                let ctrl = button(
                    "settings-sidebars-reset",
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonReset),
                    None,
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .debug_selector(|| "settings-sidebars-reset".into())
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.left_open = true;
                        s.right_open = true;
                        s.sidebar_section_order = SidebarSection::DEFAULT_ORDER.to_vec();
                        s.reset_item_section_order(cx);
                        s.library_section_open = true;
                        s.collections_section_open = true;
                        s.searches_section_open = true;
                        s.groups_section_open = true;
                        s.hidden_groups.clear();
                        s.show_hidden_groups = false;
                        s.set_tags_section_open(true, cx);
                        s.show_auto_tags = true;
                        s.collapsed_itempane_sections.clear();
                        s.sidebar_width = 244.0;
                        s.itempane_width = 390.0;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }

            // ======================== LAYOUT ========================
            "layout.card_density" => {
                let l_comf = tr(MsgId::CardDensityComfortable);
                let l_comp = tr(MsgId::CardDensityCompact);
                let ctrl = segmented(
                    "settings-card-density",
                    snap.cards.density,
                    &[
                        (CardDensity::Comfortable, l_comf.as_ref()),
                        (CardDensity::Compact, l_comp.as_ref()),
                    ],
                    theme,
                    move |density, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.card_density = density;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "layout.card_tile_mode" => {
                let l_both = tr(MsgId::CardPreviewPdfAndSite);
                let l_pdf = tr(MsgId::CardPreviewPdfOnly);
                let l_off = tr(MsgId::CommonOff);
                let ctrl = segmented(
                    "settings-card-tile-mode",
                    snap.cards.tile,
                    &[
                        (CardTileMode::PdfOrSite, l_both.as_ref()),
                        (CardTileMode::PdfOnly, l_pdf.as_ref()),
                        (CardTileMode::Off, l_off.as_ref()),
                    ],
                    theme,
                    move |mode, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.card_tile_mode = mode;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "layout.card_fetch_site_icons" => {
                let ctrl = toggle_switch(
                    "settings-card-fetch-site-icons",
                    snap.cards.fetch_site_icons,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.card_fetch_site_icons = !s.card_fetch_site_icons;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "layout.card_tags" => {
                let ctrl = toggle_switch("settings-card-tags", snap.cards.show_tags, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_card_tags = !s.show_card_tags;
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "layout.card_star" => {
                let ctrl = toggle_switch("settings-card-star", snap.cards.show_star, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_card_star = !s.show_card_star;
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "layout.card_icons" => {
                let ctrl = toggle_switch("settings-card-icons", snap.cards.show_icons, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_card_icons = !s.show_card_icons;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "layout.list_checkboxes" => {
                let ctrl =
                    toggle_switch("settings-list-checkboxes", snap.cards.show_checkbox, theme)
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.show_list_checkboxes = !s.show_list_checkboxes;
                                s.save_prefs_now();
                                cx.notify();
                            });
                        })
                        .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "layout.itempane_header" => {
                let l_exp = tr(MsgId::SettingsHeaderExpanded);
                let l_comp = tr(MsgId::CardDensityCompact);
                let ctrl = segmented(
                    "settings-itempane-header-mode",
                    snap.itempane_header_mode,
                    &[
                        (ItemPaneHeaderMode::Expanded, l_exp.as_ref()),
                        (ItemPaneHeaderMode::Compact, l_comp.as_ref()),
                    ],
                    theme,
                    move |mode, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.itempane_header_mode = mode;
                            s.itempane_header_height = None;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "layout.prepare_previews" => {
                let l_bat = tr(MsgId::SettingsPreviewsOffBattery);
                let l_all = tr(MsgId::SettingsPreviewsAlways);
                let ctrl = segmented(
                    "settings-prepare-previews",
                    snap.prepare_previews,
                    &[
                        (PreparePreviews::PluggedIn, l_bat.as_ref()),
                        (PreparePreviews::Always, l_all.as_ref()),
                    ],
                    theme,
                    move |when, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.prepare_previews = when;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "layout.reset" => {
                let ctrl = button(
                    "settings-layout-reset",
                    zn_ui_theme::tr(zn_i18n::MsgId::SetRowLayoutResetLbl),
                    None,
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.left_open = true;
                        s.right_open = true;
                        s.sidebar_width = 244.0;
                        s.itempane_width = 390.0;
                        s.itempane_header_mode = ItemPaneHeaderMode::Expanded;
                        s.itempane_header_height = None;
                        s.collections_fraction = 0.62;
                        s.view_mode = ViewMode::Cards;
                        s.reset_card_defaults(cx);
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }

            // ======================== READER ========================
            #[cfg(not(target_arch = "wasm32"))]
            "reader.open_with" => {
                let l_def = tr(MsgId::SettingsPdfOpenDefaultApp);
                let l_other = tr(MsgId::SettingsPdfOpenAnotherApp);
                let options: &[(PdfOpenWith, &str)] = &[
                    (PdfOpenWith::Zinc, "Zinc"),
                    (PdfOpenWith::System, l_def.as_ref()),
                    (PdfOpenWith::App, l_other.as_ref()),
                ];
                let choose = state.clone();
                let bar = segmented("settings-reader-open-with", snap.pdf_open_with, options, theme, move |with, _w, cx| {
                    state.update(cx, |s, cx| s.set_pdf_open_with(with, cx));
                });
                let small = |text: String| {
                    div().text_size(px(12. * theme.scale)).text_color(theme.muted_foreground).child(text)
                };
                let app = snap.pdf_app.as_ref().filter(|_| snap.pdf_open_with == PdfOpenWith::App);
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(div().flex().child(bar))
                    .children(app.map(|app| {
                        
                            div()
                                .debug_selector(|| "settings-reader-app".into())
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(small(app.clone()).min_w_0().overflow_hidden().text_ellipsis())
                                .child(
                                    button(
                                        "settings-reader-app-choose",
                                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsChooseEllipsis),
                                        Some("folder-open"),
                                        ButtonVariant::Outline,
                                        26.,
                                        theme,
                                    )
                                    .on_click(move |_ev, _window, cx| {
                                        choose.update(cx, |s, cx| s.choose_pdf_app(cx));
                                    }),
                                )
                    }))
                    .when(snap.pdf_open_with != PdfOpenWith::Zinc, |d| {
                        d.child(small(tr(MsgId::SettingsReaderOtherAppNote).to_string()))
                    })
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "reader.zoom" => {
                let is_open = self.open_dropdown == Some("reader_zoom");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let l_fit_w = tr(MsgId::ReaderZoomFitWidth);
                let h_fit_w = tr(MsgId::SettingsReaderFillWidth);
                let l_fit_p = tr(MsgId::ReaderZoomFitPage);
                let h_fit_p = tr(MsgId::SettingsReaderEntirePage);
                let h_actual = tr(MsgId::SettingsReaderActualSize);
                let zoom_options: &[(&'static str, &str, Option<&str>)] = &[
                    ("fit-width", l_fit_w.as_ref(), Some(h_fit_w.as_ref())),
                    ("fit-page", l_fit_p.as_ref(), Some(h_fit_p.as_ref())),
                    ("100", "100%", Some(h_actual.as_ref())),
                    ("125", "125%", None),
                    ("150", "150%", None),
                ];
                let ctrl = choice_dropdown_str(
                    "settings-reader-zoom-dd",
                    170.,
                    &snap.reader_default_zoom,
                    zoom_options,
                    is_open,
                    theme,
                    move |_window, cx| {
                        view_toggle.update(cx, |this, cx| this.toggle_dropdown("reader_zoom", cx));
                    },
                    move |val, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.reader_default_zoom = val.to_owned();
                            s.save_prefs_now();
                            cx.notify();
                        });
                        view_close.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "reader.appearance" => {
                let l_norm = tr(MsgId::SettingsReaderThemeNormal);
                let l_dark = tr(MsgId::MenuThemeDark);
                let l_sepia = tr(MsgId::SettingsReaderThemeSepia);
                let appearance_options: &[(&'static str, &str)] = &[
                    ("normal", l_norm.as_ref()),
                    ("dark", l_dark.as_ref()),
                    ("sepia", l_sepia.as_ref()),
                ];
                let cur = appearance_options
                    .iter()
                    .find(|(v, _)| *v == snap.reader_appearance)
                    .map(|(v, _)| *v)
                    .unwrap_or("normal");
                let ctrl = segmented(
                    "settings-reader-appearance",
                    cur,
                    appearance_options,
                    theme,
                    move |val, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.reader_appearance = val.to_owned();
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "reader.gpu_rendering" => {
                let cpu_only = snap.graphics_mode == GraphicsMode::Cpu;
                let cpu_desc = tr(MsgId::SettingsReaderGpuCpuOverridden);
                let desc = if cpu_only {
                    Some(cpu_desc.as_ref())
                } else {
                    row_desc_str
                };
                let effective = !cpu_only && snap.pdf_gpu_rendering;
                let ctrl = toggle_switch("settings-reader-gpu-rendering", effective, theme)
                    .when(!cpu_only, |el| {
                        el.on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.pdf_gpu_rendering = !s.pdf_gpu_rendering;
                                s.save_prefs_now();
                                cx.notify();
                            });
                        })
                    })
                    .when(cpu_only, |el| el.opacity(0.5))
                    .into_any_element();
                setting_row(row_label_str, desc, last, ctrl, theme)
            }
            "reader.scroll_mode" => {
                let l_vert = tr(MsgId::SettingsReaderScrollVertical);
                let l_horiz = tr(MsgId::SettingsReaderScrollHorizontal);
                let l_wrap = tr(MsgId::SettingsReaderScrollWrapped);
                let scroll_options: &[(&'static str, &str)] = &[
                    ("vertical", l_vert.as_ref()),
                    ("horizontal", l_horiz.as_ref()),
                    ("wrapped", l_wrap.as_ref()),
                ];
                let cur = scroll_options
                    .iter()
                    .find(|(v, _)| *v == snap.reader_scroll_mode)
                    .map(|(v, _)| *v)
                    .unwrap_or("vertical");
                let ctrl = segmented(
                    "settings-reader-scroll",
                    cur,
                    scroll_options,
                    theme,
                    move |val, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.reader_scroll_mode = val.to_owned();
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "reader.spread_mode" => {
                let l_none = tr(MsgId::GroupNone);
                let l_odd = tr(MsgId::SettingsReaderSpreadOdd);
                let l_even = tr(MsgId::SettingsReaderSpreadEven);
                let spread_options: &[(&'static str, &str)] = &[
                    ("none", l_none.as_ref()),
                    ("odd", l_odd.as_ref()),
                    ("even", l_even.as_ref()),
                ];
                let cur = spread_options
                    .iter()
                    .find(|(v, _)| *v == snap.reader_spread_mode)
                    .map(|(v, _)| *v)
                    .unwrap_or("none");
                let ctrl = segmented(
                    "settings-reader-spread",
                    cur,
                    spread_options,
                    theme,
                    move |val, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.reader_spread_mode = val.to_owned();
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "reader.reading_view" => {
                let ctrl = toggle_switch(
                    "settings-reader-reading-view",
                    snap.reader_open_reading_view,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.reader_open_reading_view = !s.reader_open_reading_view;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "reader.text_recognition" => {
                let recognition = &state.read(cx).text_recognition;
                let (installed, downloading) = (recognition.installed(), recognition.downloading);
                let status = if downloading {
                    status_badge(tr(MsgId::SettingsStatusDownloading).as_ref(), BadgeTone::Muted, theme)
                } else if installed {
                    status_badge(tr(MsgId::ChromeInstalled).as_ref(), BadgeTone::Success, theme)
                } else {
                    status_badge(tr(MsgId::SettingsStatusNotInstalled).as_ref(), BadgeTone::Muted, theme)
                };
                let size = recognition.download_size();
                let action = if installed {
                    button(
                        "settings-recognition-remove",
                        zn_ui_theme::tr(zn_i18n::MsgId::CommonRemove),
                        None,
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .debug_selector(|| "settings-recognition-remove".into())
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| s.remove_text_recognition(cx));
                    })
                } else {
                    button(
                        "settings-recognition-download",
                        tr_args(MsgId::SettingsDownloadSizeBtn, &[("size", size.as_str())]),
                        Some("download"),
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .debug_selector(|| "settings-recognition-download".into())
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| s.download_text_recognition(cx));
                    })
                };
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(status)
                    .when(!downloading, |d| d.child(action))
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "reader.reset" => {
                let ctrl = button(
                    "settings-reader-reset",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsRestoreDefaults),
                    None,
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.reader_default_zoom = "fit-width".into();
                        s.reader_appearance = "normal".into();
                        s.reader_scroll_mode = "vertical".into();
                        s.reader_spread_mode = "none".into();
                        s.reader_open_reading_view = false;
                        s.pdf_open_with = PdfOpenWith::Zinc;
                        s.pdf_gpu_rendering = true;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            _ => empty_setting_row(meta, last, theme),
        }
    }

    fn render_cite_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let row_label = localized_setting_label(meta);
        let row_desc = localized_setting_description(meta);
        let row_label_str = row_label.as_ref();
        let row_desc_str = row_desc.as_deref();
        match meta.id {
            // ======================== CITE ========================
            "cite.engine" => {
                let ctrl = self
                    .render_cite_engine_cards(snap, theme, cx)
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "cite.paper_urls" => {
                let ctrl = toggle_switch(
                    "settings-cite-paper-urls",
                    snap.cite_paper_article_urls,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        let include = !s.cite_paper_article_urls;
                        s.set_cite_paper_article_urls(include, cx);
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "cite.style" => {
                let ctrl = self
                    .render_cite_style_and_preview(snap, theme, cx)
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "cite.install" => {
                let ctrl = self.render_csl_install_form(theme, cx).into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "cite.universal.hotkey_enabled" => {
                #[cfg(target_arch = "wasm32")]
                {
                    let state_open = state.clone();
                    let ctrl = div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.))
                                .child(status_badge(zn_ui_theme::tr(zn_i18n::MsgId::SettingsDesktopCiteMgrTitle), BadgeTone::Primary, theme))
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsDesktopCiteMgrBody)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    button(
                                        "settings-download-citation-manager",
                                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsDownloadCiteMgr),
                                        Some("download"),
                                        ButtonVariant::Primary,
                                        28.,
                                        theme,
                                    )
                                    .debug_selector(|| "settings-download-citation-manager".into())
                                    .on_click(move |_ev, _window, cx| {
                                        cx.open_url("https://github.com/ABorakati/zinc/releases/latest");
                                    }),
                                )
                                .child(
                                    button(
                                        "settings-cite-universal-open-now",
                                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsOpenInWeb),
                                        Some("quote"),
                                        ButtonVariant::Outline,
                                        28.,
                                        theme,
                                    )
                                    .debug_selector(|| "settings-cite-universal-open-now".into())
                                    .on_click(move |_ev, _window, cx| {
                                        state_open.update(cx, |s, cx| {
                                            s.open_universal_cite_picker(cx);
                                        });
                                    }),
                                ),
                        )
                        .into_any_element();
                    setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let state_toggle = state.clone();
                    let state_open = state.clone();
                    // "Unavailable — COSMIC does not let apps ...": a badge, then the reason.
                    let status = snap.universal_hotkey_status.as_str();
                    let (status, reason) = match status.split_once(" — ") {
                        Some((status, reason)) => (status.to_owned(), Some(reason.to_owned())),
                        None => (status.to_owned(), None),
                    };
                    let tone = if !snap.universal_picker_hotkey_enabled {
                        BadgeTone::Muted
                    } else if status.starts_with("Active") {
                        BadgeTone::Success
                    } else if status == "Unavailable" || status == "Limited" {
                        BadgeTone::Error
                    } else {
                        BadgeTone::Primary
                    };
                    let mut ctrl = div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(10.))
                                        .child(
                                            toggle_switch(
                                                "settings-cite-universal-hotkey-enabled",
                                                snap.universal_picker_hotkey_enabled,
                                                theme,
                                            )
                                            .debug_selector(|| {
                                                "settings-cite-universal-hotkey-enabled".into()
                                            })
                                            .on_click(move |_ev, _window, cx| {
                                                state_toggle.update(cx, |s, cx| {
                                                    let next = !s.universal_picker_hotkey_enabled;
                                                    s.set_universal_picker_hotkey_enabled(next, cx);
                                                });
                                            }),
                                        )
                                        .child(status_badge(status, tone, theme)),
                                )
                                .child(
                                    button(
                                        "settings-cite-universal-open-now",
                                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsOpenPickerNow),
                                        Some("quote"),
                                        ButtonVariant::Outline,
                                        28.,
                                        theme,
                                    )
                                    .debug_selector(|| "settings-cite-universal-open-now".into())
                                    .on_click(move |_ev, _window, cx| {
                                        state_open.update(cx, |s, cx| {
                                            s.open_universal_cite_picker(cx);
                                        });
                                    }),
                                ),
                        );
                    let note = |text: String| {
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(text))
                    };
                    if let Some(reason) = reason {
                        ctrl = ctrl.child(
                            note(reason).debug_selector(|| "settings-cite-hotkey-reason".into()),
                        );
                    }
                    if cfg!(target_os = "linux") {
                        ctrl = ctrl
                            .child(note(tr(MsgId::SettingsCiteDesktopShortcutHint).to_string()))
                            .child(cite_picker_command_row(theme));
                    }
                    setting_row_block(
                        row_label_str,
                        row_desc_str,
                        last,
                        ctrl.into_any_element(),
                        theme,
                    )
                }
            }
            "cite.universal.hotkey" => {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = state;
                    let ctrl = div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(status_badge(tr(MsgId::SettingsStatusDesktopOnly).as_ref(), BadgeTone::Muted, theme))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsGlobalShortcutsDesktopOnly)),
                        )
                        .into_any_element();
                    setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let state_apply = state.clone();
                    let state_reset = state.clone();
                    let hk_input = self.universal_hotkey_input.clone();
                    let hk_input_apply = self.universal_hotkey_input.clone();
                    let hk_input_reset = self.universal_hotkey_input.clone();
                    let presets: &[&str] = if zn_ui_state::shortcuts::is_macos_platform() {
                        &["Cmd+Shift+Y", "Cmd+Alt+K", "Cmd+Shift+C"]
                    } else {
                        &["Ctrl+Alt+K", "Ctrl+Shift+Y", "Alt+Shift+C"]
                    };
                    let current_hk = snap.universal_picker_hotkey.clone();
                    let mut preset_row = div().flex().flex_wrap().gap(px(6.));
                    for (idx, preset) in presets.iter().enumerate() {
                        let active = current_hk.eq_ignore_ascii_case(preset);
                        let preset_owned = (*preset).to_owned();
                        let st_p = state.clone();
                        let inp_p = self.universal_hotkey_input.clone();
                        preset_row = preset_row.child(
                            button(
                                SharedString::from(format!("settings-cite-universal-hk-preset-{idx}")),
                                *preset,
                                None,
                                if active {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Outline
                                },
                                26.,
                                theme,
                            )
                            .debug_selector(move || {
                                format!("settings-cite-universal-hk-preset-{idx}")
                            })
                            .on_click(move |_ev, _window, cx| {
                                let val = preset_owned.clone();
                                inp_p.update(cx, |inp, cx| inp.set_text(val.clone(), cx));
                                st_p.update(cx, |s, cx| s.set_universal_picker_hotkey(val, cx));
                            }),
                        );
                    }
                    let ctrl = div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(div().w(px(210.)).child(hk_input))
                                .child(
                                    button(
                                        "settings-cite-universal-hk-apply",
                                        zn_ui_theme::tr(zn_i18n::MsgId::CommonApply),
                                        None,
                                        ButtonVariant::Primary,
                                        28.,
                                        theme,
                                    )
                                    .on_click(move |_ev, _window, cx| {
                                        let val = hk_input_apply.read(cx).text().trim().to_owned();
                                        if !val.is_empty() {
                                            state_apply.update(cx, |s, cx| {
                                                s.set_universal_picker_hotkey(val, cx);
                                            });
                                        }
                                    }),
                                )
                                .child(
                                    button(
                                        "settings-cite-universal-hk-reset",
                                        zn_ui_theme::tr(zn_i18n::MsgId::CommonReset),
                                        None,
                                        ButtonVariant::Outline,
                                        28.,
                                        theme,
                                    )
                                    .on_click(move |_ev, _window, cx| {
                                        let def = zn_ui_state::default_universal_picker_hotkey();
                                        hk_input_reset
                                            .update(cx, |inp, cx| inp.set_text(def.clone(), cx));
                                        state_reset.update(cx, |s, cx| {
                                            s.set_universal_picker_hotkey(def, cx);
                                        });
                                    }),
                                ),
                        )
                        .child(preset_row)
                        .into_any_element();
                    setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
                }
            }
            "cite.edge_sidebar" => {
                #[cfg(target_arch = "wasm32")]
                {
                    let ctrl = button(
                        "settings-cite-edge-download",
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsDownloadCiteMgr),
                        Some("download"),
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .debug_selector(|| "settings-cite-edge-download".into())
                    .on_click(move |_ev, _window, cx| {
                        cx.open_url("https://github.com/ABorakati/zinc/releases/latest");
                    })
                    .into_any_element();
                    setting_row(row_label_str, row_desc_str, last, ctrl, theme)
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let ctrl = toggle_switch(
                        "settings-cite-edge-tab",
                        snap.universal_picker_edge_tab_enabled,
                        theme,
                    )
                    .debug_selector(|| "settings-cite-edge-tab".into())
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            let next = !s.universal_picker_edge_tab_enabled;
                            s.set_universal_picker_edge_tab_enabled(next, cx);
                        });
                    })
                    .into_any_element();
                    setting_row(row_label_str, row_desc_str, last, ctrl, theme)
                }
            }
            "cite.universal.default_format" => {
                let current_fmt = snap.universal_picker_default_format;
                let mut pills = div().flex().flex_wrap().gap(px(6.));
                for (idx, fmt) in zn_doc_cite::UniversalCiteFormat::ALL
                    .iter()
                    .copied()
                    .enumerate()
                {
                    let active = fmt == current_fmt;
                    let st_f = state.clone();
                    pills = pills.child(
                        button(
                            SharedString::from(format!("settings-cite-universal-fmt-{idx}")),
                            zn_ui_state::universal_cite_format_label(fmt).to_string(),
                            None,
                            if active {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Outline
                            },
                            28.,
                            theme,
                        )
                        .debug_selector(move || format!("settings-cite-universal-fmt-{idx}"))
                        .on_click(move |_ev, _window, cx| {
                            st_f.update(cx, |s, cx| {
                                s.set_universal_picker_default_format(fmt, cx);
                            });
                        }),
                    );
                }
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(pills)
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(current_fmt.hint())),
                    )
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "cite.universal.latex_command" => {
                let current_cmd = snap.universal_picker_latex_command.clone();
                let mut pills = div().flex().flex_wrap().gap(px(6.));
                for (idx, cmd) in zn_doc_cite::LATEX_CITE_COMMANDS.iter().enumerate() {
                    let active = current_cmd == *cmd;
                    let cmd_owned = (*cmd).to_owned();
                    let st_c = state.clone();
                    pills = pills.child(
                        button(
                            SharedString::from(format!("settings-cite-universal-latex-{idx}")),
                            *cmd,
                            None,
                            if active {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Outline
                            },
                            28.,
                            theme,
                        )
                        .debug_selector(move || format!("settings-cite-universal-latex-{idx}"))
                        .on_click(move |_ev, _window, cx| {
                            st_c.update(cx, |s, cx| {
                                s.set_universal_picker_latex_command(cmd_owned.clone(), cx);
                            });
                        }),
                    );
                }
                setting_row_block(
                    row_label_str,
                    row_desc_str,
                    last,
                    pills.into_any_element(),
                    theme,
                )
            }
            _ => empty_setting_row(meta, last, theme),
        }
    }

    fn render_sync_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let row_label = localized_setting_label(meta);
        let row_desc = localized_setting_description(meta);
        let row_label_str = row_label.as_ref();
        let row_desc_str = row_desc.as_deref();
        match meta.id {
            // ======================== SYNC ========================
            "sync.account"
            | "sync.account.files"
            | "sync.account.push"
            | "sync.account.auto"
            | "sync.webdav"
            | "sync.account.fulltext" => crate::sync_section::render_row(
                self, &state, meta, last, snap, theme, cx,
            ),
            "sync.status" => {
                let (badge_label, tone) = match &snap.sync_status {
                    SyncState::Idle => (tr(MsgId::ChromeAddIdReady).to_string(), BadgeTone::Muted),
                    SyncState::Syncing => (
                        snap.sync_progress
                            .clone()
                            .unwrap_or_else(|| tr(MsgId::StatusSyncing).to_string()),
                        BadgeTone::Primary,
                    ),
                    SyncState::Synced(msg) => (msg.clone(), BadgeTone::Success),
                    SyncState::Error(err) => (err.clone(), BadgeTone::Error),
                };
                let state_status_dlg = state.clone();
                #[cfg(not(target_arch = "wasm32"))]
                let too = state.read(cx).could_sync_with_zotero_org().then(|| {
                    let state = state.clone();
                    button(
                        "settings-sync-zotero-org-too",
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsSyncWithZoteroToo),
                        Some("cloud"),
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .debug_selector(|| "settings-sync-zotero-org-too".into())
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| s.also_sync_with_zotero_org(cx));
                    })
                });
                #[cfg(target_arch = "wasm32")]
                let too = None::<Div>;
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .w_full()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .max_w_full()
                            .overflow_hidden()
                            .child(status_badge(badge_label, tone, theme)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "settings-sync-status-dialog",
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsOpenSyncStatus),
                                    Some("activity"),
                                    ButtonVariant::Outline,
                                    28.,
                                    theme,
                                )
                                .on_click(
                                    move |_ev, _window, cx| {
                                        state_status_dlg.update(cx, |s, cx| {
                                            s.open_dialog = Some(ActiveDialog::SyncStatus);
                                            cx.notify();
                                        });
                                    },
                                ),
                            )
                            .children(too)
                            .child(
                                button(
                                    "settings-sync-now",
                                    zn_ui_theme::tr(zn_i18n::MsgId::MenuSyncNow),
                                    Some("refresh-cw"),
                                    ButtonVariant::Primary,
                                    28.,
                                    theme,
                                )
                                .on_click(
                                    move |_ev, _window, cx| {
                                        state.update(cx, |s, cx| {
                                            s.run_menu_action(MenuAction::SyncNow, cx);
                                        });
                                    },
                                ),
                            ),
                    )
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "sync.conflict_policy" => {
                let l_ask = tr(MsgId::ChromeSyncPolicyAsk);
                let l_local = tr(MsgId::SettingsSyncConflictLocal);
                let l_remote = tr(MsgId::SettingsSyncConflictRemote);
                let l_both = tr(MsgId::SettingsSyncConflictBoth);
                let ctrl = segmented(
                    "settings-sync-conflict-policy",
                    snap.zotero_sync.settings.conflicts,
                    &[
                        (SyncConflictChoice::Ask, l_ask.as_ref()),
                        (SyncConflictChoice::Local, l_local.as_ref()),
                        (SyncConflictChoice::Remote, l_remote.as_ref()),
                        (SyncConflictChoice::Both, l_both.as_ref()),
                    ],
                    theme,
                    move |policy, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.set_zotero_sync_conflicts(policy, cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "sync.engine" => {
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(status_badge(tr(MsgId::SettingsStatusAutomatic).as_ref(), BadgeTone::Primary, theme))
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            id if id.starts_with("sync.local.") => {
                self.zotero_local.render_row(meta, last, theme, cx)
            }
            _ => empty_setting_row(meta, last, theme),
        }
    }

    fn render_files_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let row_label = localized_setting_label(meta);
        let row_desc = localized_setting_description(meta);
        let row_label_str = row_label.as_ref();
        let row_desc_str = row_desc.as_deref();
        match meta.id {
            // ======================== FILES & STORAGE ========================
            "files.database" => {
                let snap_clone_db = snap.clone();
                let items_s = format_number(snap.total_items);
                let colls_s = format_number(snap.collections_count as i64);
                let tags_s = format_number(snap.tags_count as i64);
                let stats = tr_args(
                    MsgId::SettingsLibCountsSummary,
                    &[
                        ("items", items_s.as_str()),
                        ("collections", colls_s.as_str()),
                        ("tags", tags_s.as_str()),
                    ],
                );
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(snap.db_path.clone()),
                            )
                            .child(if snap.is_demo {
                                status_badge(tr(MsgId::SettingsStatusDemoSession).as_ref(), BadgeTone::Warning, theme)
                            } else {
                                status_badge(tr(MsgId::SettingsStatusHealthy).as_ref(), BadgeTone::Success, theme)
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(stats),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "settings-change-library",
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsChangeEllipsis),
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                                        files: true,
                                        directories: false,
                                        multiple: false,
                                        prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::SettingsChooseLibraryNextTime)),
                                    });
                                    let state = this.state.clone();
                                    cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
                                        let chosen = match rx.await {
                                            Ok(Ok(Some(paths))) => paths.into_iter().next(),
                                            _ => None,
                                        };
                                        let Some(path) = chosen else {
                                            return;
                                        };
                                        #[cfg(not(target_arch = "wasm32"))]
                                        let saved = zn_base::util::library_location::save_library_setting(
                                            &path.to_string_lossy(),
                                            &zn_base::util::platform_dirs::DirInput::default(),
                                        )
                                        .map_err(|e| e.to_string());
                                        #[cfg(target_arch = "wasm32")]
                                        let saved: Result<(), String> =
                                            Err(tr(MsgId::SettingsFilesBrowserNote).to_string());
                                        state.update(cx, |s, cx| match saved {
                                            Ok(()) => {
                                                let path_s = path.display().to_string();
                                                s.toast(
                                                    tr(MsgId::SettingsFilesLibChangedTitle),
                                                    Some(
                                                        tr_args(
                                                            MsgId::SettingsFilesLibChangedBody,
                                                            &[("path", path_s.as_str())],
                                                        )
                                                        .to_string(),
                                                    ),
                                                    ToastKind::Success,
                                                    cx,
                                                );
                                            }
                                            Err(e) => s.toast(
                                                tr(MsgId::SettingsFilesLibSaveErr),
                                                Some(e),
                                                ToastKind::Error,
                                                cx,
                                            ),
                                        });
                                    })
                                    .detach();
                                })),
                            )
                            .child(
                                button(
                                    "settings-show-library",
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsShowInFolder),
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    let path = PathBuf::from(&snap_clone_db.db_path);
                                    let shown = open_directory_in_file_manager(
                                        path.parent().unwrap_or(&path),
                                    );
                                    let state = this.state.clone();
                                    state.update(cx, |s, cx| match shown {
                                        Ok(()) => {}
                                        Err(e) => s.toast(
                                            tr(MsgId::SettingsFilesOpenFolderErr),
                                            Some(e),
                                            ToastKind::Error,
                                            cx,
                                        ),
                                    });
                                    cx.notify();
                                })),
                            ),
                    )
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.backups" => {
                let ctrl = self.render_library_backups(snap, theme, cx);
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "files.attachments" => {
                let path_text = snap.stored_files_dir.clone().unwrap_or_else(|| {
                    tr(MsgId::SettingsFilesDemoSessionNote).to_string()
                });
                let show_path = path_text.clone();
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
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
                                    .child(path_text),
                            ),
                    )
                    .child(
                        div().flex().flex_row().items_center().gap(px(8.)).child(
                            button(
                                "settings-show-attachments",
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsShowInFolder),
                                Some("folder-open"),
                                ButtonVariant::Outline,
                                26.,
                                theme,
                            )
                            .on_click(cx.listener(
                                move |this, _ev, _window, cx| {
                                    let dir = PathBuf::from(&show_path);
                                    // It is made with the first stored file, so a new library has none yet.
                                    let _ = std::fs::create_dir_all(&dir);
                                    let shown = open_directory_in_file_manager(&dir);
                                    let state = this.state.clone();
                                    state.update(cx, |s, cx| match shown {
                                        Ok(()) => {}
                                        Err(e) => s.toast(
                                            tr(MsgId::SettingsFilesOpenFolderErr),
                                            Some(e),
                                            ToastKind::Error,
                                            cx,
                                        ),
                                    });
                                    cx.notify();
                                },
                            )),
                        ),
                    )
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.linked_folder" => {
                let view = snap.disk.attachment_storage.clone();
                let linked_text = view
                    .dir
                    .clone()
                    .unwrap_or_else(|| tr(MsgId::SettingsFilesLinkedNone).to_string());
                let preset_dir = view
                    .dir
                    .clone()
                    .or_else(|| {
                        // Beside the folder of stored files, never in it.
                        let stored = PathBuf::from(snap.stored_files_dir.as_deref()?);
                        Some(stored.with_file_name("attachments").to_string_lossy().into_owned())
                    })
                    .unwrap_or_default();
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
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
                                    .text_color(if view.dir.is_some() {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(linked_text),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "settings-choose-linked-folder",
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsChooseEllipsis),
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    |this, _ev, _window, cx| {
                                        this.state
                                            .update(cx, |s, cx| s.choose_linked_files_folder(cx));
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                button(
                                    "settings-zotmoov-preset",
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsUseZotMoov),
                                    Some("sparkles"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    move |this, _ev, _window, cx| {
                                        if preset_dir.is_empty() {
                                            this.state.update(cx, |s, cx| {
                                                s.toast(
                                                    tr(MsgId::SettingsFilesChooseLinkedFirst),
                                                    None,
                                                    ToastKind::Info,
                                                    cx,
                                                );
                                            });
                                        } else {
                                            let dir = preset_dir.clone();
                                            this.state.update(cx, |s, cx| {
                                                s.apply_zotmoov_files_preset(dir, cx)
                                            });
                                        }
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.patterns" => {
                let view = snap.disk.attachment_storage.clone();
                let name_draft = self.name_pattern_input.read(cx).text().to_owned();
                let example = state.read(cx).attachment_name_example(&name_draft);
                let example_text = if example.is_empty() {
                    tr(MsgId::SettingsFilesPreviewSelectItem).to_string()
                } else {
                    format!("{example}.pdf")
                };
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .w(px(120.))
                                    .flex_none()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(tr(MsgId::SettingsRowSubfolder)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .max_w(px(320.))
                                    .child(self.folder_pattern_input.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .w_full()
                            .child(
                                div()
                                    .w(px(120.))
                                    .flex_none()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(tr(MsgId::SettingsRowFileName)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .max_w(px(320.))
                                    .child(self.name_pattern_input.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .w_full()
                            .child(
                                div()
                                    .w(px(120.))
                                    .flex_none()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(tr(MsgId::SettingsRowAgentFolder)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .max_w(px(320.))
                                    .child(self.agent_folder_input.clone()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(example_text),
                    )
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(view.pattern_help.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child({
                                let default_parts = tr(MsgId::SettingsFilesDefaultParts);
                                let none_lbl = tr(MsgId::SettingsStorageNoneLower);
                                let sub = if view.subfolder.is_empty() {
                                    none_lbl.as_ref()
                                } else {
                                    view.subfolder.as_str()
                                };
                                let file = if view.file_pattern.is_empty() {
                                    default_parts.as_ref()
                                } else {
                                    view.file_pattern.as_str()
                                };
                                tr_args(
                                    MsgId::SettingsFilesCurrentPattern,
                                    &[("sub", sub), ("file", file), ("notes", view.agent_folder.as_str())],
                                )
                            }),
                    )
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.auto" => {
                let view = snap.disk.attachment_storage.clone();
                let rename = view.rename;
                let auto = view.auto;
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                toggle_switch("settings-rename-new", rename, theme).on_click(
                                    cx.listener(move |this, _ev, _window, cx| {
                                        this.state.update(cx, |s, cx| {
                                            s.save_attachment_storage(
                                                StoragePatch {
                                                    rename: Some(!rename),
                                                    ..Default::default()
                                                },
                                                cx,
                                            )
                                        });
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(tr(MsgId::SettingsRowRenameFromParent)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                toggle_switch("settings-auto-move-new", auto, theme).on_click(
                                    cx.listener(move |this, _ev, _window, cx| {
                                        this.state.update(cx, |s, cx| {
                                            s.save_attachment_storage(
                                                StoragePatch {
                                                    auto: Some(!auto),
                                                    ..Default::default()
                                                },
                                                cx,
                                            )
                                        });
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(tr(MsgId::SettingsRowMoveNewToLinked)),
                            ),
                    )
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.base_dir" => {
                let base = snap.disk.attachment_base_dir.clone();
                let mode_text = match base.mode {
                    BaseDirMode::Zotero => tr(MsgId::SettingsFilesBaseZotero),
                    BaseDirMode::Custom => tr(MsgId::SettingsFilesBaseCustom),
                    BaseDirMode::None => tr(MsgId::SettingsFilesBaseNone),
                };
                let path_text = base
                    .effective
                    .clone()
                    .unwrap_or_else(|| tr(MsgId::SettingsShortcutsNotSet).to_string());
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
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
                            .child(icon("folder-tree", 14., theme.muted_foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(path_text),
                            )
                            .child(status_badge(mode_text, BadgeTone::Muted, theme)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "settings-choose-base-dir",
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsChooseEllipsis),
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    |this, _ev, _window, cx| {
                                        this.state.update(cx, |s, cx| s.choose_linked_base_dir(cx));
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                button(
                                    "settings-base-dir-zotero",
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsUseZoteroFolder),
                                    Some("rotate-ccw"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    |this, _ev, _window, cx| {
                                        this.state.update(cx, |s, cx| {
                                            s.save_attachment_base_dir(
                                                BaseDirMode::Zotero,
                                                None,
                                                cx,
                                            )
                                        });
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.watched_enabled" | "files.watched_folders" => {
                self.watched_folders.render_row(meta, last, theme, cx)
            }
            _ => empty_setting_row(meta, last, theme),
        }
    }

    fn render_plugins_and_integrations_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let row_label = localized_setting_label(meta);
        let row_desc = localized_setting_description(meta);
        let row_label_str = row_label.as_ref();
        let row_desc_str = row_desc.as_deref();
        match meta.id {
            // ======================== PLUGINS ========================
            "plugins.runtime" => {
                let aot_ready = snap.service_status.wasmtime_ready;
                let mixed_picker = cx.can_select_mixed_files_and_dirs();
                let mut ctrl = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(if aot_ready {
                        status_badge(tr(MsgId::SettingsStatusSandboxActive).as_ref(), BadgeTone::Success, theme)
                    } else {
                        status_badge(tr(MsgId::SettingsStatusSandboxStandby).as_ref(), BadgeTone::Muted, theme)
                    });
                if mixed_picker {
                    ctrl = ctrl.child(
                        button(
                            "settings-install-plugin",
                            zn_ui_theme::tr(zn_i18n::MsgId::ChromeInstallPluginEllipsis),
                            Some("plus"),
                            ButtonVariant::Primary,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.browse_install_plugin(cx);
                        })),
                    );
                } else {
                    ctrl = ctrl
                        .child(
                            button(
                                "settings-install-plugin",
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsInstallFileEllipsis),
                                Some("plus"),
                                ButtonVariant::Primary,
                                28.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.browse_install_plugin_file(cx);
                            })),
                        )
                        .child(
                            button(
                                "settings-install-plugin-folder",
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsInstallFolderEllipsis),
                                Some("folder-open"),
                                ButtonVariant::Outline,
                                28.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.browse_install_plugin_folder(cx);
                            })),
                        );
                }
                let ctrl = ctrl
                    .child(
                        button(
                            "settings-open-plugin-mgr",
                            zn_ui_theme::tr(zn_i18n::MsgId::MenuManagePlugins),
                            Some("puzzle"),
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.run_menu_action(MenuAction::OpenPluginManager, cx);
                            });
                        }),
                    )
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "plugins.installed" => {
                let ctrl = self.render_plugins_list(snap, theme, cx).into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "plugins.web_extractors" => crate::extractors_section::render_wasm_extractors_row(
                meta,
                last,
                &snap.disk.web_extractors,
                theme,
                cx,
            ),
            "plugins.zotero_translators" => {
                crate::extractors_section::render_zotero_translators_row(
                    &state,
                    meta,
                    last,
                    &snap.disk.web_extractors,
                    theme,
                    cx,
                )
            }

            // ======================== INTEGRATIONS ========================
            "integrations.services" => {
                let ctrl = self
                    .render_local_services_card(snap, theme)
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "integrations.zotero_port" => crate::zotero_port_section::render_zotero_port_row(
                &state,
                meta,
                last,
                &snap.service_status,
                theme,
                cx,
            ),
            "integrations.connectors" => {
                let ctrl = self
                    .render_word_browser_connector_card(snap, theme, cx)
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "integrations.browser" => {
                let (_, badge_label, badge_tone) = if cfg!(target_arch = "wasm32") {
                    (
                        String::new(),
                        tr(MsgId::SettingsStatusDesktopOnly).to_string(),
                        BadgeTone::Muted,
                    )
                } else {
                    crate::zotero_port_section::connector_service_row_summary(&snap.service_status)
                };
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(status_badge(badge_label, badge_tone, theme))
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "integrations.word" => {
                let word_badge = word_addin_status_badge(
                    current_settings_platform(),
                    snap.integrations_loaded,
                    snap.integrations_status.word.installed,
                );
                let (wp_label, wp_tone) = if cfg!(target_arch = "wasm32") {
                    (tr(MsgId::SettingsStatusDesktopOnly), BadgeTone::Muted)
                } else {
                    crate::zotero_port_section::word_processor_integration_badge(
                        snap.service_status.word_processor_port_state,
                    )
                };
                let mut ctrl = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.));
                if let Some((label, tone)) = word_badge {
                    ctrl = ctrl.child(status_badge(label, tone, theme));
                }
                let ctrl = ctrl
                    .child(status_badge(wp_label, wp_tone, theme))
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "integrations.mcp" => crate::mcp_section::render_mcp_row(
                snap.other_ai_apps,
                crate::mcp_section::WordAddin {
                    installed: cfg!(target_os = "windows")
                        && (snap.integrations_status.word.installed || !snap.integrations_loaded),
                    follows_switch: snap.word_addin_follows_ai_switch,
                },
                self.mcp_client,
                &state,
                meta,
                last,
                snap.service_status.mcp_enabled || snap.service_status.connector_running,
                theme,
                cx,
            ),
            "integrations.agent_files_section" => {
                let ctrl = toggle_switch("settings-agent-files-section", snap.agent_files_section, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.agent_files_section = !s.agent_files_section;
                            if !s.agent_files_section && s.detached_sections.contains(&ItemSection::AgentFiles) {
                                s.request_section_move(ItemSection::AgentFiles, SectionDestination::ItemPane, cx);
                            }
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.terminal_command" => {
                let ctrl = terminal_command_control(
                    snap.terminal_command,
                    snap.integrations_busy.is_some(),
                    &state,
                    theme,
                );
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "integrations.ai_skill" => {
                let ctrl = ai_skill_control(
                    snap.ai_skill,
                    snap.integrations_busy.is_some(),
                    &state,
                    theme,
                );
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "integrations.ai_chat" => {
                #[cfg(not(target_arch = "wasm32"))]
                let ctrl = toggle_switch("settings-ai-chat-enabled", snap.ai_chat_enabled, theme)
                    .debug_selector(|| "settings-ai-chat-enabled".into())
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| s.set_ai_chat_enabled(!s.ai_chat.enabled, cx));
                    })
                    .into_any_element();
                #[cfg(target_arch = "wasm32")]
                let ctrl = div()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(tr(MsgId::SettingsStatusDesktopOnly))
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }

            // ======================== SHORTCUTS ========================
            "shortcuts.reference" => {
                let ctrl = self
                    .render_shortcuts_reference(theme, cx)
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            _ => empty_setting_row(meta, last, theme),
        }
    }

    fn render_updates_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        theme: &ThemeTokens,
        _state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let row_label = localized_setting_label(meta);
        let row_desc = localized_setting_description(meta);
        let row_label_str = row_label.as_ref();
        let row_desc_str = row_desc.as_deref();
        match meta.id {
            // ======================== UPDATES ========================
            "updates.version" => {
                let version_note = match &self.update_state {
                    UpdateUiState::Checking => tr(MsgId::SettingsUpdateChecking).to_string(),
                    UpdateUiState::Available(m) => {
                        let ver = zn_updater::updater::display_version(&m.version);
                        tr_args(MsgId::SettingsUpdateAvailableVer, &[("version", ver.as_str())])
                            .to_string()
                    }
                    UpdateUiState::Downloading { manifest: m, received, total } => download_label(
                        &zn_updater::updater::display_version(&m.version),
                        *received,
                        *total,
                    ),
                    UpdateUiState::Downloaded { version, .. } => tr_args(
                        MsgId::SettingsUpdateDownloadedReady,
                        &[("version", version.as_str())],
                    )
                    .to_string(),
                    UpdateUiState::NoFeed => tr(MsgId::SettingsUpdateOffShort).to_string(),
                    _ => tr(MsgId::SettingsUpdateUpToDate).to_string(),
                };
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(4.))
                    .child(status_badge(
                        zinc_version_label(),
                        BadgeTone::Primary,
                        theme,
                    ))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(version_note),
                    )
                    .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "updates.channel" => {
                let view_handle = cx.entity();
                let l_stable = tr(MsgId::SettingsUpdateChannelStable);
                let l_beta = tr(MsgId::SettingsUpdateChannelBeta);
                let ctrl = segmented(
                    "settings-updates-channel",
                    self.extra.update_channel,
                    &[
                        (UpdateChannel::Stable, l_stable.as_ref()),
                        (UpdateChannel::Beta, l_beta.as_ref()),
                    ],
                    theme,
                    move |channel, _window, cx| {
                        view_handle.update(cx, |this, cx| {
                            this.extra.update_channel = channel;
                            this.extra.save();
                            this.update_state = UpdateUiState::Idle;
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "updates.auto_check" => {
                let ctrl = toggle_switch(
                    "settings-updates-auto-check",
                    self.extra.auto_update_check,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.extra.auto_update_check = !this.extra.auto_update_check;
                    this.extra.save();
                    cx.notify();
                }))
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "updates.auto_download" => {
                let ctrl = toggle_switch(
                    "settings-updates-auto-download",
                    self.extra.auto_update_download,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.extra.auto_update_download = !this.extra.auto_update_download;
                    this.extra.save();
                    cx.notify();
                }))
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "updates.check" => match &self.update_state {
                UpdateUiState::Available(manifest) => {
                    let display_ver = zn_updater::updater::display_version(&manifest.version);
                    let notes_text = manifest.notes.trim().to_owned();
                    let manifest_for_dl = manifest.clone();
                    let mut panel = div().flex().flex_col().gap(px(10.)).w_full().child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(status_badge(
                                tr_args(
                                    MsgId::SettingsUpdateAvailableVer,
                                    &[("version", display_ver.as_str())],
                                ),
                                BadgeTone::Primary,
                                theme,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        button(
                                            "settings-updates-download",
                                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsDownloadUpdate),
                                            Some("download"),
                                            ButtonVariant::Primary,
                                            28.,
                                            theme,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _ev, _window, cx| {
                                                this.download_available_update(
                                                    manifest_for_dl.clone(),
                                                    cx,
                                                );
                                            }),
                                        ),
                                    )
                                    .child(
                                        button(
                                            "settings-updates-check",
                                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsCheckAgain),
                                            Some("refresh-cw"),
                                            ButtonVariant::Outline,
                                            28.,
                                            theme,
                                        )
                                        .on_click(
                                            cx.listener(|this, _ev, _window, cx| {
                                                this.check_for_updates(cx);
                                            }),
                                        ),
                                    ),
                            ),
                    );
                    if !notes_text.is_empty() {
                        panel = panel.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .p(px(10.))
                                .rounded(px(theme.radius_md))
                                .bg(theme.muted)
                                .border_1()
                                .border_color(theme.border_soft)
                                .child(
                                    div()
                                        .text_size(px(11.5 * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(tr(MsgId::SettingsBtnWhatsNew)),
                                )
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child(notes_text),
                                ),
                        );
                    }
                    setting_row_block(
                        row_label_str,
                        row_desc_str,
                        last,
                        panel.into_any_element(),
                        theme,
                    )
                }
                UpdateUiState::Downloaded {
                    version,
                    path,
                    manifest,
                    manual_reason,
                    install_error,
                } => crate::update_section::downloaded_row(
                    meta,
                    last,
                    version,
                    path,
                    manifest,
                    manual_reason.as_ref(),
                    install_error.as_ref(),
                    theme,
                    cx,
                ),
                UpdateUiState::Error(msg) => {
                    let err_msg = msg.clone();
                    let panel = div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .w_full()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(status_badge(zn_ui_theme::tr(zn_i18n::MsgId::SettingsCouldNotCheckUpdates),
                                    BadgeTone::Warning,
                                    theme,
                                ))
                                .child(
                                    button(
                                        "settings-updates-check",
                                        zn_ui_theme::tr(zn_i18n::MsgId::MenuCheckForUpdates),
                                        Some("download"),
                                        ButtonVariant::Outline,
                                        28.,
                                        theme,
                                    )
                                    .on_click(cx.listener(
                                        |this, _ev, _window, cx| {
                                            this.check_for_updates(cx);
                                        },
                                    )),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(err_msg),
                        );
                    setting_row_block(
                        row_label_str,
                        row_desc_str,
                        last,
                        panel.into_any_element(),
                        theme,
                    )
                }
                _ => {
                    let (badge_text, badge_tone, button_label) = match &self.update_state {
                        UpdateUiState::Checking => (
                            tr(MsgId::SettingsUpdateChecking).to_string(),
                            BadgeTone::Primary,
                            tr(MsgId::SettingsStatusChecking),
                        ),
                        UpdateUiState::Downloading { manifest: m, received, total } => (
                            download_label(
                                &zn_updater::updater::display_version(&m.version),
                                *received,
                                *total,
                            ),
                            BadgeTone::Primary,
                            tr(MsgId::SettingsStatusDownloading),
                        ),
                        UpdateUiState::UpToDate => {
                            let ver = zinc_version_label();
                            (
                                tr_args(
                                    MsgId::SettingsUpdateUpToDateVer,
                                    &[("version", ver.as_str())],
                                )
                                .to_string(),
                                BadgeTone::Success,
                                tr(MsgId::MenuCheckForUpdates),
                            )
                        }
                        UpdateUiState::NoFeed => (
                            zinc_version_label(),
                            BadgeTone::Muted,
                            tr(MsgId::MenuCheckForUpdates),
                        ),
                        _ => {
                            let ch = self.extra.update_channel.label();
                            (
                                tr_args(
                                    MsgId::SettingsUpdateUpToDateChannel,
                                    &[("channel", ch.as_ref())],
                                )
                                .to_string(),
                                BadgeTone::Success,
                                tr(MsgId::MenuCheckForUpdates),
                            )
                        }
                    };
                    let progress = match &self.update_state {
                        UpdateUiState::Downloading { received, total, .. } => {
                            Some(download_bar(*received, *total, theme))
                        }
                        _ => None,
                    };
                    let ctrl = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_end()
                                .gap(px(6.))
                                .child(status_badge(badge_text, badge_tone, theme))
                                .children(progress),
                        )
                        .child(
                            button(
                                "settings-updates-check",
                                button_label,
                                Some("download"),
                                ButtonVariant::Outline,
                                28.,
                                theme,
                            )
                            .on_click(cx.listener(
                                |this, _ev, _window, cx| {
                                    this.check_for_updates(cx);
                                },
                            )),
                        )
                        .into_any_element();
                    setting_row(row_label_str, row_desc_str, last, ctrl, theme)
                }
            },
            _ => empty_setting_row(meta, last, theme),
        }
    }

    fn render_advanced_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let row_label = localized_setting_label(meta);
        let row_desc = localized_setting_description(meta);
        let row_label_str = row_label.as_ref();
        let row_desc_str = row_desc.as_deref();
        match meta.id {
            // ======================== ADVANCED & MAINTENANCE ========================
            "advanced.diagnostics" => {
                let ctrl = button(
                    "settings-advanced-diagnostics",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsGenerateDiagReport),
                    Some("activity"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.open_dialog = Some(ActiveDialog::DiagnosticReport);
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "advanced.first_run" => {
                let ctrl = button(
                    "settings-advanced-first-run",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsFirstRunSetup),
                    Some("sparkles"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.open_dialog = Some(ActiveDialog::FirstRun);
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "advanced.data_dir" => {
                let data_dir = resolve_data_directory(snap);
                let snap_clone = snap.clone();
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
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
                            .min_w_0()
                            .flex_1()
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
                                    .child(data_dir.display().to_string()),
                            ),
                    )
                    .child(
                        button(
                            "settings-advanced-open-data-dir",
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsOpenLibraryFolder),
                            Some("folder-open"),
                            ButtonVariant::Outline,
                            26.,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                this.open_data_directory(&snap_clone, cx);
                            },
                        )),
                    )
                    .into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.save_log_zip" => {
                let ctrl = button(
                    "settings-advanced-save-log-zip",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsSaveLogZip),
                    Some("save"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.save_log_zip_choose_path(cx));
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.relink_files" => {
                let ctrl = button(
                    "settings-advanced-relink-files",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsRelinkFiles),
                    Some("link"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.relink_files_choose_folder(cx));
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.import_tag_colors" => {
                let ctrl = button(
                    "settings-advanced-import-tag-colors",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsImportTagColours),
                    Some("palette"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.import_zotero_tag_colors(cx));
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.import_saved_searches" => {
                let ctrl = button(
                    "settings-advanced-import-saved-searches",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsImportSavedSearches),
                    Some("search"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.import_zotero_saved_searches(cx));
                })
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "advanced.verify_db" => {
                let mut row = div().flex().flex_row().items_center().gap(px(8.));
                if let Some((ok, ref msg)) = self.db_verify_status {
                    row = row.child(status_badge(
                        msg.clone(),
                        if ok {
                            BadgeTone::Success
                        } else {
                            BadgeTone::Error
                        },
                        theme,
                    ));
                }
                row = row.child(
                    button(
                        "settings-advanced-verify-db",
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsVerifyLibrary),
                        Some("shield-check"),
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.verify_library_database(cx);
                    })),
                );
                setting_row(
                    row_label_str,
                    row_desc_str,
                    last,
                    row.into_any_element(),
                    theme,
                )
            }
            // ======================== DEVELOPER TOOLS ========================
            "experimental.hot_reload" => {
                let ctrl = if zn_ui_theme::HOT_RELOAD_ACTIVE {
                    status_badge(tr(MsgId::SettingsStatusActive).as_ref(), BadgeTone::Success, theme)
                } else {
                    status_badge(tr(MsgId::SettingsStatusInactive).as_ref(), BadgeTone::Muted, theme)
                }
                .into_any_element();
                setting_row(row_label_str, row_desc_str, last, ctrl, theme)
            }
            "experimental.engines" => {
                let ctrl = self.render_engines_list(theme).into_any_element();
                setting_row_block(row_label_str, row_desc_str, last, ctrl, theme)
            }
            _ => empty_setting_row(meta, last, theme),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl SettingsView {
    fn render_library_backups(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let text = |text: String, color: gpui::Hsla| {
            div()
                .text_size(px(12. * theme.scale))
                .text_color(color)
                .child(text)
        };
        let switches = self.render_backup_switches(snap, theme, cx);
        let copies = &snap.disk.library_copies;
        let none = copies.is_empty().then(|| {
            text(tr(MsgId::SettingsFilesNoBackups).to_string(), theme.muted_foreground)
        });
        let asked = self
            .confirm_restore
            .as_ref()
            .and_then(|path| copies.iter().find(|copy| copy.path == *path));
        let rows = copies.iter().enumerate().map(|(i, copy)| {
            let path = copy.path.clone();
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(text(copy.made.clone(), theme.foreground))
                .child(
                    text(copy.what.to_owned(), theme.muted_foreground)
                        .flex_1()
                        .min_w_0(),
                )
                .child(text(copy.size.clone(), theme.muted_foreground))
                .child(
                    button(
                        ("settings-restore-backup", i),
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsDiagRestoreEllipsis),
                        None,
                        ButtonVariant::Outline,
                        26.,
                        theme,
                    )
                    .debug_selector(move || format!("settings-restore-backup-{i}"))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.confirm_restore = Some(path.clone());
                        cx.notify();
                    })),
                )
        });
        let question = asked.map(|copy| {
            let library = snap.db_path.clone();
            let path = copy.path.clone();
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.warning)
                .px(px(12.))
                .py(px(10.))
                .child(text(
                    tr_args(
                        MsgId::SettingsBackupRestorePrompt,
                        &[("date", copy.made.as_str())],
                    )
                    .to_string(),
                    theme.foreground,
                ))
                .child(text(
                    tr(MsgId::SettingsBackupRestoreSyncNote).to_string(),
                    theme.muted_foreground,
                ))
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(
                            button(
                                "settings-restore-cancel",
                                zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
                                None,
                                ButtonVariant::Outline,
                                26.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.confirm_restore = None;
                                cx.notify();
                            })),
                        )
                        .child(
                            button(
                                "settings-restore-confirm",
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsRestoreAndRestart),
                                None,
                                ButtonVariant::Primary,
                                26.,
                                theme,
                            )
                            .debug_selector(|| "settings-restore-confirm".into())
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.confirm_restore = None;
                                this.state.clone().update(cx, |state, cx| {
                                    state.restore_library_copy(library.clone(), path.clone(), cx);
                                });
                            })),
                        ),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(switches)
            .children(question)
            .children(none)
            .children(rows)
            .child(
                div()
                    .pt(px(10.))
                    .border_t_1()
                    .border_color(theme.border)
                    .child(text(tr(MsgId::SettingsBackupSameDisk).to_string(), theme.muted_foreground)),
            )
            .child(
                text(tr(MsgId::SettingsBackupOwnScript).to_string(), theme.muted_foreground)
                    .debug_selector(|| "settings-backup-own-script".into()),
            )
            .child(
                text("zinc backup-library backup.sqlite --exclude-cache-data".to_owned(), theme.foreground)
                    .font_family(theme.font_mono.clone()),
            )
            .into_any_element()
    }

    /// The switches for the backups before a sync. Turning these off and leaving out cache data ask
    /// first, in a dialog.
    fn render_backup_switches(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        use zn_ui_state::BackupQuestion;
        fn ask(state: &mut AppState, question: BackupQuestion, cx: &mut Context<AppState>) {
            state.open_dialog = Some(ActiveDialog::ConfirmBackupChange(question));
            cx.notify();
        }
        let text = |text: SharedString| {
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.foreground)
                .child(text)
        };
        let on = snap.disk.backs_up_before_sync;
        let bytes: u64 = snap.disk.library_copies.iter().filter(|c| c.before_sync).map(|c| c.bytes).sum();
        let size = (bytes > 0).then(|| zn_ui_state::size_in_mb(bytes));
        let label = tr(MsgId::SettingsBackupBeforeSync);
        let daily = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(text(label.clone()).flex_1().min_w_0())
            .child(
                toggle_switch("settings-backup-before-sync", on, theme)
                    .aria_label(label)
                    .debug_selector(|| "settings-backup-before-sync".into())
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.state.clone().update(cx, |s, cx| {
                            if on {
                                ask(s, BackupQuestion::TurnOff { size: size.clone() }, cx);
                            } else {
                                s.set_backup_before_sync(true, false, cx);
                            }
                        });
                    })),
            );
        let exclude = snap.disk.backups_exclude_cache_data;
        let label = tr(MsgId::SettingsBackupExcludeCache);
        let without_cache = on.then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
                    div().flex_1().min_w_0().child(text(label.clone())).child(
                        text(tr(MsgId::SettingsBackupExcludeCacheDesc)).text_color(theme.muted_foreground),
                    ),
                )
                .child(
                    toggle_switch("settings-backup-exclude-cache", exclude, theme)
                        .aria_label(label)
                        .debug_selector(|| "settings-backup-exclude-cache".into())
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.state.clone().update(cx, |s, cx| {
                                if exclude {
                                    s.set_backups_exclude_cache_data(false, cx);
                                } else {
                                    ask(s, BackupQuestion::ExcludeCacheData, cx);
                                }
                            });
                        })),
                )
        });
        div().flex().flex_col().gap(px(8.)).child(daily).children(without_cache)
    }
}

/// Formats a language option label and optional secondary English-name hint for the
/// Settings > Appearance > Language menu. When more than one pack provides the same language
/// (for example a built-in language plus a third-party pack, or two third-party packs), third-party
/// packs are distinguished by their pack name.
fn format_language_dropdown_option(
    lang: &zn_i18n::LanguageInfo,
    langs: &[zn_i18n::LanguageInfo],
) -> (SharedString, Option<SharedString>) {
    let duplicate_locale = langs
        .iter()
        .filter(|other| other.locale.eq_ignore_ascii_case(&lang.locale))
        .count()
        > 1;
    let label = if duplicate_locale && lang.trust == zn_i18n::PackTrust::ThirdParty {
        let pack_label = lang
            .pack_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(lang.plugin_id.as_deref())
            .unwrap_or(&lang.locale);
        SharedString::from(format!("{} ({pack_label})", lang.native_name))
    } else {
        SharedString::from(lang.native_name.clone())
    };
    let hint = if lang.english_name != lang.native_name {
        Some(SharedString::from(lang.english_name.clone()))
    } else {
        None
    };
    (label, hint)
}

/// Active index in the Settings > Appearance > Language dropdown:
/// option `0` is `"System language"`, followed by `langs` (`1..=langs.len()`).
/// When nothing was saved (`None`), show `"English"` rather than `"System language"`.
/// When a saved third-party pack is disabled or missing, show the active fallback language
/// (built-in pack for that language, or English) without erasing the saved preference.
fn language_dropdown_active_index(
    saved_pref: Option<&str>,
    langs: &[zn_i18n::LanguageInfo],
    active_info: &zn_i18n::LanguageInfo,
) -> usize {
    let english_idx = langs
        .iter()
        .position(|l| {
            l.trust == zn_i18n::PackTrust::BuiltIn
                && l.locale.eq_ignore_ascii_case(zn_i18n::ENGLISH_LOCALE)
        })
        .map(|i| i + 1)
        .unwrap_or(1);
    let active_selector = active_info.selector();
    let fallback_idx = langs
        .iter()
        .position(|l| l.selector().eq_ignore_ascii_case(&active_selector))
        .map(|i| i + 1)
        .unwrap_or(english_idx);
    match saved_pref {
        None => english_idx,
        Some(pref) if pref.eq_ignore_ascii_case(zn_i18n::SYSTEM_LOCALE_PREF) => 0,
        Some(pref) => langs
            .iter()
            .position(|l| l.selector().eq_ignore_ascii_case(pref))
            .or_else(|| {
                if pref.contains(':') {
                    None
                } else {
                    langs
                        .iter()
                        .position(|l| {
                            l.trust == zn_i18n::PackTrust::BuiltIn
                                && l.locale.eq_ignore_ascii_case(pref)
                        })
                        .or_else(|| {
                            langs
                                .iter()
                                .position(|l| l.locale.eq_ignore_ascii_case(pref))
                        })
                }
            })
            .map(|i| i + 1)
            .unwrap_or(fallback_idx),
    }
}

#[cfg(test)]
mod language_dropdown_tests {
    use super::{format_language_dropdown_option, language_dropdown_active_index};

    #[test]
    fn no_saved_choice_selects_english_not_system() {
        let langs = zn_i18n::available_languages(false);
        let en = langs.iter().find(|l| l.locale == "en").unwrap();
        let idx_none = language_dropdown_active_index(None, &langs, en);
        assert_ne!(idx_none, 0, "None must show English, not System language");
        assert_eq!(langs[idx_none - 1].locale, "en");
        assert_eq!(langs[idx_none - 1].native_name, "English");

        let idx_sys = language_dropdown_active_index(Some("system"), &langs, en);
        assert_eq!(idx_sys, 0, "explicit system must select System language");

        let zh = langs.iter().find(|l| l.locale == "zh-Hans").unwrap();
        let idx_zh = language_dropdown_active_index(Some("zh-Hans"), &langs, zh);
        assert_eq!(langs[idx_zh - 1].locale, "zh-Hans");
    }

    #[test]
    fn duplicate_locales_show_pack_name_and_missing_pack_shows_active_fallback() {
        let mut langs = zn_i18n::available_languages(false);
        let ext_zh = zn_i18n::LanguageInfo {
            locale: "zh-Hans".into(),
            native_name: "简体中文".into(),
            english_name: "Simplified Chinese".into(),
            direction: zn_i18n::TextDir::Ltr,
            trust: zn_i18n::PackTrust::ThirdParty,
            review_status: zn_i18n::ReviewStatus::Reviewed,
            plugin_id: Some("community-zh@example.org".into()),
            pack_name: Some("Community Chinese".into()),
        };
        let fr_a = zn_i18n::LanguageInfo {
            locale: "fr".into(),
            native_name: "Français".into(),
            english_name: "French".into(),
            direction: zn_i18n::TextDir::Ltr,
            trust: zn_i18n::PackTrust::ThirdParty,
            review_status: zn_i18n::ReviewStatus::Reviewed,
            plugin_id: Some("fr-a@example.org".into()),
            pack_name: Some("French (Pack A)".into()),
        };
        let fr_b = zn_i18n::LanguageInfo {
            locale: "fr".into(),
            native_name: "Français".into(),
            english_name: "French".into(),
            direction: zn_i18n::TextDir::Ltr,
            trust: zn_i18n::PackTrust::ThirdParty,
            review_status: zn_i18n::ReviewStatus::Reviewed,
            plugin_id: Some("fr-b@example.org".into()),
            pack_name: Some("French (Pack B)".into()),
        };
        langs.push(ext_zh.clone());
        langs.push(fr_a.clone());
        langs.push(fr_b.clone());

        let builtin_zh = langs
            .iter()
            .find(|l| l.locale == "zh-Hans" && l.trust == zn_i18n::PackTrust::BuiltIn)
            .unwrap();
        let (builtin_label, _) = format_language_dropdown_option(builtin_zh, &langs);
        let (ext_label, _) = format_language_dropdown_option(&ext_zh, &langs);
        assert_eq!(builtin_label.as_ref(), "简体中文");
        assert_eq!(ext_label.as_ref(), "简体中文 (Community Chinese)");

        let (fr_a_label, _) = format_language_dropdown_option(&fr_a, &langs);
        let (fr_b_label, _) = format_language_dropdown_option(&fr_b, &langs);
        assert_eq!(fr_a_label.as_ref(), "Français (French (Pack A))");
        assert_eq!(fr_b_label.as_ref(), "Français (French (Pack B))");

        // Bare "zh-Hans" selects built-in zh-Hans, while selector selects external pack.
        let idx_builtin = language_dropdown_active_index(Some("zh-Hans"), &langs, builtin_zh);
        assert_eq!(langs[idx_builtin - 1].trust, zn_i18n::PackTrust::BuiltIn);
        let idx_ext = language_dropdown_active_index(
            Some("zh-Hans:community-zh@example.org"),
            &langs,
            &ext_zh,
        );
        assert_eq!(
            langs[idx_ext - 1].plugin_id.as_deref(),
            Some("community-zh@example.org")
        );

        // When saved external zh-Hans pack is missing, dropdown reflects active fallback (built-in zh-Hans).
        let without_ext: Vec<_> = langs
            .iter()
            .filter(|l| l.plugin_id.as_deref() != Some("community-zh@example.org"))
            .cloned()
            .collect();
        let idx_fallback = language_dropdown_active_index(
            Some("zh-Hans:community-zh@example.org"),
            &without_ext,
            builtin_zh,
        );
        assert_eq!(without_ext[idx_fallback - 1].locale, "zh-Hans");
        assert_eq!(
            without_ext[idx_fallback - 1].trust,
            zn_i18n::PackTrust::BuiltIn
        );
    }
}
