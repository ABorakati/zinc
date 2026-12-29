//! Renders individual settings rows grouped by settings section.

#[cfg(not(target_arch = "wasm32"))]
use zn_ui_state::BaseDirMode;
use zn_engine_ctl::ai_skill::AiSkill;
use zn_engine_ctl::terminal_command::TerminalCommand;
use zn_ui_state::{CardDensity, CardTileMode, PdfOpenWith, SidebarSection, SyncConflictChoice};

use crate::controls::{choice_dropdown, choice_dropdown_str, setting_row_block};

use super::*;

/// The sections of the left sidebar in their order, with buttons that move each one.
fn sidebar_order_rows(
    state: Entity<AppState>,
    order: &[SidebarSection],
    theme: &ThemeTokens,
) -> Div {
    let mut rows = div().flex().flex_col().w_full().max_w(px(560.));
    for (place, section) in order.iter().copied().enumerate() {
        let mover = |name: &str, label: &'static str, icon: &'static str, target: Option<SidebarSection>| {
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
                        .child(section.label()),
                )
                .child(mover("up", "Up", "chevron-up", above))
                .child(mover("down", "Down", "chevron-down", below)),
        );
    }
    rows
}

/// The command that opens the citation picker, with a button that copies it.
#[cfg(not(target_arch = "wasm32"))]
fn cite_picker_command_row(state: Entity<AppState>, theme: &ThemeTokens) -> Div {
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
                "Copy command",
                Some("copy"),
                ButtonVariant::Outline,
                24.,
                theme,
            )
            .debug_selector(|| "settings-cite-picker-command-copy".into())
            .on_click(move |_ev, _window, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(command.to_string()));
                state.update(cx, |s, cx| {
                    s.toast("Copied the command", None, ToastKind::Success, cx);
                });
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
        TerminalCommand::On => ("On", BadgeTone::Success),
        TerminalCommand::Off => ("Off", BadgeTone::Muted),
        TerminalCommand::Unavailable if cfg!(target_arch = "wasm32") => {
            ("Desktop only", BadgeTone::Muted)
        }
        TerminalCommand::Unavailable => ("Not in this copy", BadgeTone::Muted),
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
                    if on { "Remove command" } else { "Add command" },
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
        AiSkill::On => ("On", BadgeTone::Success),
        AiSkill::Off => ("Off", BadgeTone::Muted),
        AiSkill::Unavailable if cfg!(target_arch = "wasm32") => {
            ("Desktop only", BadgeTone::Muted)
        }
        AiSkill::Unavailable => ("Not in this copy", BadgeTone::Muted),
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
                    if on { "Remove skill" } else { "Add skill" },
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
        meta.label,
        meta.description,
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
        match meta.id {
            // ======================== APPEARANCE ========================
            "appearance.mode" => {
                let ctrl = segmented(
                    "settings-theme-mode",
                    snap.theme_mode,
                    &[
                        (ThemeMode::Light, "Light"),
                        (ThemeMode::Dark, "Dark"),
                        (ThemeMode::System, "System"),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.palette" => {
                let ctrl = self
                    .render_palette_picker(snap, theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.scheme" => {
                let ctrl = self
                    .render_scheme_picker(snap, theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.font" => {
                let ctrl = self.render_font_picker(snap, theme, cx).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.title_font" => {
                let is_open = self.open_dropdown == Some("title_font");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let ctrl = choice_dropdown(
                    "settings-title-font-dd",
                    210.,
                    snap.title_font,
                    &[
                        (
                            TitleFontChoice::Manrope,
                            TitleFontChoice::Manrope.label(),
                            Some("Default"),
                        ),
                        (
                            TitleFontChoice::MatchUi,
                            TitleFontChoice::MatchUi.label(),
                            Some("Same as interface"),
                        ),
                        (
                            TitleFontChoice::SourceSerif4,
                            TitleFontChoice::SourceSerif4.label(),
                            Some("Editorial serif"),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.card_surface" => {
                let ctrl = segmented(
                    "settings-card-surface",
                    snap.card_surface,
                    &[
                        (CardSurfaceStyle::Quiet, CardSurfaceStyle::Quiet.label()),
                        (
                            CardSurfaceStyle::Outlined,
                            CardSurfaceStyle::Outlined.label(),
                        ),
                        (
                            CardSurfaceStyle::Elevated,
                            CardSurfaceStyle::Elevated.label(),
                        ),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.section_header" => {
                let ctrl = segmented(
                    "settings-section-header",
                    snap.section_header,
                    &[
                        (
                            SectionHeaderStyle::Neutral,
                            SectionHeaderStyle::Neutral.label(),
                        ),
                        (
                            SectionHeaderStyle::Tinted,
                            SectionHeaderStyle::Tinted.label(),
                        ),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.item_header" => {
                let ctrl = segmented(
                    "settings-item-header",
                    snap.item_header_style,
                    &[
                        (ItemHeaderStyle::Tinted, "Tinted"),
                        (ItemHeaderStyle::Neutral, "Neutral"),
                        (ItemHeaderStyle::Transparent, "Plain"),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.journal_color" => {
                let ctrl = self
                    .render_journal_color_picker(snap, theme, cx)
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.contrast" => {
                let ctrl = segmented(
                    "settings-contrast",
                    snap.contrast_level,
                    &[
                        (ContrastLevel::Standard, "Standard"),
                        (ContrastLevel::High, "High"),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.corners" => {
                let ctrl = segmented(
                    "settings-corners",
                    snap.corner_style,
                    &[
                        (CornerStyle::Rounded, "Rounded"),
                        (CornerStyle::Subtle, "Subtle"),
                        (CornerStyle::Sharp, "Sharp"),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.custom_theme" => {
                let ctrl = self
                    .render_custom_theme_section(snap, theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.pointer_glow" => {
                let ctrl = toggle_switch("settings-pointer-glow", snap.pointer_glow, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| s.set_pointer_glow(!s.pointer_glow, cx));
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.reset" => {
                let ctrl = button(
                    "settings-appearance-reset",
                    "Reset",
                    None,
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.reset_appearance(cx);
                }))
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                                "Title bar preference saved",
                                Some("Restart Zinc to apply the window frame change.".into()),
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
                                    "Desktop uses app-drawn title bars",
                                    Some("This Wayland desktop does not draw native title bars, so Zinc keeps its window buttons visible.".into()),
                                    ToastKind::Info,
                                    cx,
                                );
                            });
                        } else if next && !has_csd {
                            state.update(cx, |s, cx| {
                                s.toast(
                                    "Desktop window frame active",
                                    Some("A compositor is required for themed window frames on X11.".into()),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.quick_search" => {
                let is_open = self.open_dropdown == Some("quick_search");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let ctrl = choice_dropdown(
                    "settings-quick-search-dd",
                    220.,
                    snap.qmode,
                    &[
                        (
                            QuickSearchMode::TitleCreatorYear,
                            "Title, Creator, Year",
                            Some("Fastest"),
                        ),
                        (
                            QuickSearchMode::Fields,
                            "All Fields & Tags",
                            Some("Metadata & tags"),
                        ),
                        (
                            QuickSearchMode::Everything,
                            "Everything",
                            Some("Includes notes"),
                        ),
                        (
                            QuickSearchMode::Fulltext,
                            "Full text",
                            Some("Includes PDF text"),
                        ),
                        (
                            QuickSearchMode::Semantic,
                            "Semantic & Hybrid",
                            Some("Meaning + keywords"),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.view_mode" => {
                let ctrl = segmented(
                    "settings-view-mode",
                    snap.view_mode,
                    &[(ViewMode::Cards, "Cards"), (ViewMode::Table, "Table")],
                    theme,
                    move |vm, _window, cx| {
                        state.update(cx, |s, cx| s.set_view_mode(vm, cx));
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.group_by" => {
                let is_open = self.open_dropdown == Some("group_by");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let ctrl = choice_dropdown(
                    "settings-group-by-dd",
                    190.,
                    snap.group_by,
                    &[
                        (GroupBy::None, "No grouping", None),
                        (GroupBy::Year, "Year", None),
                        (GroupBy::ItemType, "Item type", None),
                        (GroupBy::Publication, "Publication", None),
                        (GroupBy::FirstAuthor, "First author", None),
                        (GroupBy::DateAdded, "Date added", None),
                        (GroupBy::DateModified, "Date modified", None),
                        (GroupBy::HasPdf, "Has PDF", None),
                        (GroupBy::Language, "Language", None),
                        (GroupBy::Publisher, "Publisher", None),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                            "Apply",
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
                    meta.label,
                    meta.description,
                    last,
                    row.into_any_element(),
                    theme,
                )
            }
            "general.item_menu" => setting_row_block(
                meta.label,
                meta.description,
                last,
                self.item_menu_view.clone().into_any_element(),
                theme,
            ),
            "general.locate_engines" => setting_row_block(
                meta.label,
                meta.description,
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.graphics_mode" => {
                let ctrl = segmented(
                    "settings-graphics-mode",
                    snap.graphics_mode,
                    &[
                        (GraphicsMode::Auto, GraphicsMode::Auto.label()),
                        (GraphicsMode::Cpu, GraphicsMode::Cpu.label()),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.graphics_pdf_gpu" => {
                let cpu_only = snap.graphics_mode == GraphicsMode::Cpu;
                let desc = if cpu_only {
                    Some("Overridden while Graphics acceleration is set to CPU only.")
                } else {
                    meta.description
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
                setting_row(meta.label, desc, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "general.graphics_embeddings_gpu" => {
                let cpu_only = snap.graphics_mode == GraphicsMode::Cpu;
                let desc = if cpu_only {
                    Some("Overridden while Graphics acceleration is set to CPU only.")
                } else {
                    meta.description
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
                setting_row(meta.label, desc, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "general.graphics_onnx_gpu" => {
                let cpu_only = snap.graphics_mode == GraphicsMode::Cpu;
                let desc = if cpu_only {
                    Some("Overridden while Graphics acceleration is set to CPU only.")
                } else {
                    meta.description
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
                setting_row(meta.label, desc, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "general.proxies_list" => {
                let mut col = div().flex().flex_col().gap(px(8.)).w_full();
                if snap.proxy_config.proxies.is_empty() {
                    col = col.child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("No proxies yet."),
                    );
                }
                for (idx, rule) in snap.proxy_config.proxies.iter().enumerate() {
                    let sites = if rule.hosts.is_empty() {
                        "any site".to_owned()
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
                                            .child(format!("Used for: {sites}")),
                                    ),
                            )
                            .child(
                                button(
                                    SharedString::from(format!("settings-proxy-remove-{idx}")),
                                    "Remove",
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
                                    "Add",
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
                            .child(
                                "Type your library's address pattern, for example \
                                 %h.ezproxy.example.edu/%p. %h is the site and %p is the page.",
                            ),
                    );
                setting_row_block(
                    meta.label,
                    meta.description,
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "sidebars.order" => setting_row_block(
                meta.label,
                meta.description,
                last,
                sidebar_order_rows(state, &snap.sidebar_section_order, theme).into_any_element(),
                theme,
            ),
            "sidebars.reset" => {
                let ctrl = button(
                    "settings-sidebars-reset",
                    "Reset",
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
                        s.set_tags_section_open(true, cx);
                        s.show_auto_tags = true;
                        s.collapsed_itempane_sections.clear();
                        s.sidebar_width = 244.0;
                        s.itempane_width = 390.0;
                        s.save_prefs_now();
                        s.toast("Sidebars reset", None, ToastKind::Success, cx);
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== LAYOUT ========================
            "layout.card_density" => {
                let ctrl = segmented(
                    "settings-card-density",
                    snap.cards.density,
                    &[
                        (CardDensity::Comfortable, "Comfortable"),
                        (CardDensity::Compact, "Compact"),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "layout.card_tile_mode" => {
                let ctrl = segmented(
                    "settings-card-tile-mode",
                    snap.cards.tile,
                    &[
                        (CardTileMode::PdfOrSite, "PDF & Site"),
                        (CardTileMode::PdfOnly, "PDF only"),
                        (CardTileMode::Off, "Off"),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "layout.itempane_header" => {
                let ctrl = segmented(
                    "settings-itempane-header-mode",
                    snap.itempane_header_mode,
                    &[
                        (ItemPaneHeaderMode::Expanded, "Expanded"),
                        (ItemPaneHeaderMode::Compact, "Compact"),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "layout.reset" => {
                let ctrl = button(
                    "settings-layout-reset",
                    "Reset layout",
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
                        s.toast("Layout reset", None, ToastKind::Success, cx);
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== READER ========================
            #[cfg(not(target_arch = "wasm32"))]
            "reader.open_with" => {
                const OPTIONS: &[(PdfOpenWith, &str)] = &[
                    (PdfOpenWith::Zinc, "Zinc"),
                    (PdfOpenWith::System, "Default app"),
                    (PdfOpenWith::App, "Another app"),
                ];
                let choose = state.clone();
                let bar = segmented("settings-reader-open-with", snap.pdf_open_with, OPTIONS, theme, move |with, _w, cx| {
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
                                        "Choose…",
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
                        d.child(small(
                            "Search results and links to a page still open in Zinc. Your highlights and notes show in \
                             another app after you click Save to PDF in the Annotations tab of Zinc's reader."
                                .to_owned(),
                        ))
                    })
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "reader.zoom" => {
                let is_open = self.open_dropdown == Some("reader_zoom");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let ctrl = choice_dropdown_str(
                    "settings-reader-zoom-dd",
                    170.,
                    &snap.reader_default_zoom,
                    READER_ZOOM_OPTIONS,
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "reader.appearance" => {
                let cur = READER_APPEARANCE_OPTIONS
                    .iter()
                    .find(|(v, _)| *v == snap.reader_appearance)
                    .map(|(v, _)| *v)
                    .unwrap_or("normal");
                let ctrl = segmented(
                    "settings-reader-appearance",
                    cur,
                    READER_APPEARANCE_OPTIONS,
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "reader.gpu_rendering" => {
                let cpu_only = snap.graphics_mode == GraphicsMode::Cpu;
                let desc = if cpu_only {
                    Some("Overridden by CPU only in Settings > General > Graphics & Acceleration.")
                } else {
                    meta.description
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
                setting_row(meta.label, desc, last, ctrl, theme)
            }
            "reader.scroll_mode" => {
                let cur = READER_SCROLL_OPTIONS
                    .iter()
                    .find(|(v, _)| *v == snap.reader_scroll_mode)
                    .map(|(v, _)| *v)
                    .unwrap_or("vertical");
                let ctrl = segmented(
                    "settings-reader-scroll",
                    cur,
                    READER_SCROLL_OPTIONS,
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "reader.spread_mode" => {
                let cur = READER_SPREAD_OPTIONS
                    .iter()
                    .find(|(v, _)| *v == snap.reader_spread_mode)
                    .map(|(v, _)| *v)
                    .unwrap_or("none");
                let ctrl = segmented(
                    "settings-reader-spread",
                    cur,
                    READER_SPREAD_OPTIONS,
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "reader.text_recognition" => {
                let recognition = &state.read(cx).text_recognition;
                let (installed, downloading) = (recognition.installed(), recognition.downloading);
                let status = if downloading {
                    status_badge("Downloading\u{2026}", BadgeTone::Muted, theme)
                } else if installed {
                    status_badge("Installed", BadgeTone::Success, theme)
                } else {
                    status_badge("Not installed", BadgeTone::Muted, theme)
                };
                let size = recognition.download_size();
                let action = if installed {
                    button(
                        "settings-recognition-remove",
                        "Remove",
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
                        format!("Download ({size})"),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "reader.reset" => {
                let ctrl = button(
                    "settings-reader-reset",
                    "Restore defaults",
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
                        s.toast("Reader defaults restored", None, ToastKind::Info, cx);
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
        match meta.id {
            // ======================== CITE ========================
            "cite.engine" => {
                let ctrl = self
                    .render_cite_engine_cards(snap, theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "cite.style" => {
                let ctrl = self
                    .render_cite_style_and_preview(snap, theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "cite.install" => {
                let ctrl = self.render_csl_install_form(theme, cx).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
                                .child(status_badge("Desktop Citation Manager", BadgeTone::Primary, theme))
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child("Download Zinc Citation Manager (Windows, macOS, Linux) for the system-wide search box and always-on right-edge sidebar over Word, LibreOffice, Google Docs, and any app."),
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
                                        "Download Citation Manager",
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
                                        "Open in Web",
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
                    setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
                                        "Open Picker Now",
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
                            .child(note(
                                "To cite with Zinc closed, add a custom shortcut in your desktop's \
                                 keyboard settings that runs this command:"
                                    .to_owned(),
                            ))
                            .child(cite_picker_command_row(state.clone(), theme));
                    }
                    setting_row_block(
                        meta.label,
                        meta.description,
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
                        .child(status_badge("Desktop only", BadgeTone::Muted, theme))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child("Custom global shortcuts are available in the Zinc desktop app."),
                        )
                        .into_any_element();
                    setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
                                        "Apply",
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
                                        "Reset",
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
                    setting_row_block(meta.label, meta.description, last, ctrl, theme)
                }
            }
            "cite.edge_sidebar" => {
                #[cfg(target_arch = "wasm32")]
                {
                    let ctrl = button(
                        "settings-cite-edge-download",
                        "Download Citation Manager",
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
                    setting_row(meta.label, meta.description, last, ctrl, theme)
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
                    setting_row(meta.label, meta.description, last, ctrl, theme)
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
                            fmt.label(),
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
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
                    meta.label,
                    meta.description,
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
                    SyncState::Idle => ("Ready".to_owned(), BadgeTone::Muted),
                    SyncState::Syncing => (
                        snap.sync_progress.clone().unwrap_or_else(|| "Syncing…".to_owned()),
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
                        "Sync with zotero.org too",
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
                                    "Open Sync Status & Conflicts…",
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
                                    "Sync Now",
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
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "sync.conflict_policy" => {
                let ctrl = segmented(
                    "settings-sync-conflict-policy",
                    snap.zotero_sync.settings.conflicts,
                    &[
                        (SyncConflictChoice::Ask, "Ask"),
                        (SyncConflictChoice::Local, "Local"),
                        (SyncConflictChoice::Remote, "Remote"),
                        (SyncConflictChoice::Both, "Both"),
                    ],
                    theme,
                    move |policy, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.set_zotero_sync_conflicts(policy, cx);
                            s.toast(
                                format!("Conflict policy: {}", policy.label()),
                                None,
                                ToastKind::Info,
                                cx,
                            );
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "sync.engine" => {
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(status_badge("Automatic", BadgeTone::Primary, theme))
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
        match meta.id {
            // ======================== FILES & STORAGE ========================
            "files.database" => {
                let snap_clone_db = snap.clone();
                let stats = format!(
                    "{} items · {} collections · {} tags",
                    format_number(snap.total_items),
                    format_number(snap.collections_count as i64),
                    format_number(snap.tags_count as i64),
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
                                status_badge("Demo session", BadgeTone::Warning, theme)
                            } else {
                                status_badge("Healthy", BadgeTone::Success, theme)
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
                                    "Change…",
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
                                        prompt: Some("Choose the library file to open next time".into()),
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
                                        let saved: Result<(), String> = Err(
                                            "The browser edition keeps its library in the browser".to_owned(),
                                        );
                                        state.update(cx, |s, cx| match saved {
                                            Ok(()) => s.toast(
                                                "Library file changed",
                                                Some(format!(
                                                    "Restart Zinc to open {}",
                                                    path.display()
                                                )),
                                                ToastKind::Success,
                                                cx,
                                            ),
                                            Err(e) => s.toast(
                                                "Could not save the library file",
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
                                    "Show in Folder",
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
                                        Ok(()) => s.toast(
                                            "Opened the library's folder",
                                            Some(snap_clone_db.db_path.clone()),
                                            ToastKind::Info,
                                            cx,
                                        ),
                                        Err(e) => s.toast(
                                            "Could not open the folder",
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
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.backups" => {
                let ctrl = self.render_library_backups(snap, theme, cx);
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "files.attachments" => {
                let path_text = snap.stored_files_dir.clone().unwrap_or_else(|| {
                    "Temporary demo session — files are not saved to disk".into()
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
                                "Show in Folder",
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
                                        Ok(()) => s.toast(
                                            "Opened the attachments folder",
                                            Some(show_path.clone()),
                                            ToastKind::Info,
                                            cx,
                                        ),
                                        Err(e) => s.toast(
                                            "Could not open the folder",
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
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.linked_folder" => {
                let view = snap.disk.attachment_storage.clone();
                let linked_text = view
                    .dir
                    .clone()
                    .unwrap_or_else(|| "None — new files stay in the attachments folder".into());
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
                                    "Choose…",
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
                                    "Use ZotMoov Settings",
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
                                                    "Choose the linked files folder first",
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
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.patterns" => {
                let view = snap.disk.attachment_storage.clone();
                let name_draft = self.name_pattern_input.read(cx).text().to_owned();
                let example = state.read(cx).attachment_name_example(&name_draft);
                let example_text = if example.is_empty() {
                    "Select an item to see the name it makes".to_owned()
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
                                    .child("Subfolder"),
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
                                    .child("File name"),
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
                            .child(format!(
                                "Current: subfolder \"{}\", file name \"{}\"",
                                if view.subfolder.is_empty() {
                                    "none"
                                } else {
                                    view.subfolder.as_str()
                                },
                                if view.file_pattern.is_empty() {
                                    "author, year, title"
                                } else {
                                    view.file_pattern.as_str()
                                },
                            )),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
                                    .child("Rename new attachments from the parent item"),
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
                                    .child("Move new files into the linked files folder"),
                            ),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.base_dir" => {
                let base = snap.disk.attachment_base_dir.clone();
                let mode_text = match base.mode {
                    BaseDirMode::Zotero => "Zotero's folder",
                    BaseDirMode::Custom => "This folder",
                    BaseDirMode::None => "None — relative paths are left unresolved",
                };
                let path_text = base.effective.clone().unwrap_or_else(|| "Not set".into());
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
                                    "Choose…",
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
                                    "Use Zotero's Folder",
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
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
                        status_badge("Sandbox Active", BadgeTone::Success, theme)
                    } else {
                        status_badge("Sandbox Standby", BadgeTone::Muted, theme)
                    });
                if mixed_picker {
                    ctrl = ctrl.child(
                        button(
                            "settings-install-plugin",
                            "Install Plugin…",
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
                                "Install File…",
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
                                "Install Folder…",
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
                            "Manage Plugins…",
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "plugins.installed" => {
                let ctrl = self.render_plugins_list(snap, theme, cx).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.browser" => {
                let (_, badge_label, badge_tone) = if cfg!(target_arch = "wasm32") {
                    (String::new(), "Desktop only".to_owned(), BadgeTone::Muted)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.word" => {
                let word_badge = word_addin_status_badge(
                    current_settings_platform(),
                    snap.integrations_loaded,
                    snap.integrations_status.word.installed,
                );
                let (wp_label, wp_tone) = if cfg!(target_arch = "wasm32") {
                    ("Desktop only", BadgeTone::Muted)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.mcp" => crate::mcp_section::render_mcp_row(
                self.mcp_client,
                &state,
                meta,
                last,
                snap.service_status.mcp_enabled || snap.service_status.connector_running,
                theme,
                cx,
            ),
            "integrations.terminal_command" => {
                let ctrl = terminal_command_control(
                    snap.terminal_command,
                    snap.integrations_busy.is_some(),
                    &state,
                    theme,
                );
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.ai_skill" => {
                let ctrl = ai_skill_control(
                    snap.ai_skill,
                    snap.integrations_busy.is_some(),
                    &state,
                    theme,
                );
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.ai_chat" => {
                #[cfg(not(target_arch = "wasm32"))]
                let ctrl = toggle_switch("settings-ai-chat-enabled", snap.ai_chat_enabled, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| s.set_ai_chat_enabled(!s.ai_chat.enabled, cx));
                    })
                    .into_any_element();
                #[cfg(target_arch = "wasm32")]
                let ctrl = div()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("Desktop only")
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== SHORTCUTS ========================
            "shortcuts.reference" => {
                let ctrl = self
                    .render_shortcuts_reference(theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
        match meta.id {
            // ======================== UPDATES ========================
            "updates.version" => {
                let version_note = match &self.update_state {
                    UpdateUiState::Checking => "Checking for updates…".to_owned(),
                    UpdateUiState::Available(m) => {
                        format!(
                            "Update available: Zinc {}",
                            zn_updater::updater::display_version(&m.version)
                        )
                    }
                    UpdateUiState::Downloading { manifest: m, received, total } => download_label(
                        &zn_updater::updater::display_version(&m.version),
                        *received,
                        *total,
                    ),
                    UpdateUiState::Downloaded { version, .. } => {
                        format!("Zinc {version} downloaded and ready to install.")
                    }
                    UpdateUiState::NoFeed => "Automatic updates are off for this copy.".to_owned(),
                    _ => "You're up to date.".to_owned(),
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "updates.channel" => {
                let view_handle = cx.entity();
                let ctrl = segmented(
                    "settings-updates-channel",
                    self.extra.update_channel,
                    &[
                        (UpdateChannel::Stable, "Stable"),
                        (UpdateChannel::Beta, "Beta"),
                    ],
                    theme,
                    move |channel, _window, cx| {
                        view_handle.update(cx, |this, cx| {
                            this.extra.update_channel = channel;
                            this.extra.save();
                            this.update_state = UpdateUiState::Idle;
                            this.state.update(cx, |s, cx| {
                                s.toast(
                                    format!("Update channel set to {}", channel.label()),
                                    None,
                                    ToastKind::Info,
                                    cx,
                                );
                            });
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                                format!("Update available: Zinc {display_ver}"),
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
                                            "Download Update",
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
                                            "Check Again",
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
                                        .child("What's new"),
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
                        meta.label,
                        meta.description,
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
                    &self.state,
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
                                .child(status_badge(
                                    "Could not check for updates",
                                    BadgeTone::Warning,
                                    theme,
                                ))
                                .child(
                                    button(
                                        "settings-updates-check",
                                        "Check for Updates",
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
                        meta.label,
                        meta.description,
                        last,
                        panel.into_any_element(),
                        theme,
                    )
                }
                _ => {
                    let (badge_text, badge_tone, button_label) = match &self.update_state {
                        UpdateUiState::Checking => (
                            "Checking for updates…".to_owned(),
                            BadgeTone::Primary,
                            "Checking…",
                        ),
                        UpdateUiState::Downloading { manifest: m, received, total } => (
                            download_label(
                                &zn_updater::updater::display_version(&m.version),
                                *received,
                                *total,
                            ),
                            BadgeTone::Primary,
                            "Downloading…",
                        ),
                        UpdateUiState::UpToDate => (
                            format!("You're up to date ({})", zinc_version_label()),
                            BadgeTone::Success,
                            "Check for Updates",
                        ),
                        UpdateUiState::NoFeed => {
                            (zinc_version_label(), BadgeTone::Muted, "Check for Updates")
                        }
                        _ => (
                            format!("Up to date · {}", self.extra.update_channel.label()),
                            BadgeTone::Success,
                            "Check for Updates",
                        ),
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
                    setting_row(meta.label, meta.description, last, ctrl, theme)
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
        match meta.id {
            // ======================== ADVANCED & MAINTENANCE ========================
            "advanced.diagnostics" => {
                let ctrl = button(
                    "settings-advanced-diagnostics",
                    "Generate Diagnostic Report…",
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "advanced.first_run" => {
                let ctrl = button(
                    "settings-advanced-first-run",
                    "First-Run Library Setup…",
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
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                            "Open Library Folder",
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
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.save_log_zip" => {
                let ctrl = button(
                    "settings-advanced-save-log-zip",
                    "Save Log as Zip…",
                    Some("save"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.save_log_zip_choose_path(cx));
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.relink_files" => {
                let ctrl = button(
                    "settings-advanced-relink-files",
                    "Relink Files…",
                    Some("link"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.relink_files_choose_folder(cx));
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.import_tag_colors" => {
                let ctrl = button(
                    "settings-advanced-import-tag-colors",
                    "Import Tag Colours",
                    Some("palette"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.import_zotero_tag_colors(cx));
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.import_saved_searches" => {
                let ctrl = button(
                    "settings-advanced-import-saved-searches",
                    "Import Saved Searches",
                    Some("search"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.import_zotero_saved_searches(cx));
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                        "Verify Library",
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
                    meta.label,
                    meta.description,
                    last,
                    row.into_any_element(),
                    theme,
                )
            }
            // ======================== DEVELOPER TOOLS ========================
            "experimental.hot_reload" => {
                let ctrl = if zn_ui_theme::HOT_RELOAD_ACTIVE {
                    status_badge("Active", BadgeTone::Success, theme)
                } else {
                    status_badge("Inactive", BadgeTone::Muted, theme)
                }
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "experimental.engines" => {
                let ctrl = self.render_engines_list(theme).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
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
        let copies = &snap.disk.library_copies;
        if copies.is_empty() {
            return text("No backups yet".to_owned(), theme.muted_foreground).into_any_element();
        }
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
                        "Restore…",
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
                    format!(
                        "Go back to your library as it was on {}? Zinc restarts. The library you have now \
                         is kept and added to this list.",
                        copy.made
                    ),
                    theme.foreground,
                ))
                .child(text(
                    "Nothing on zotero.org changes, and syncing stays off until you press Sync Now. That \
                     sync brings in newer changes from zotero.org again."
                        .to_owned(),
                    theme.muted_foreground,
                ))
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(
                            button(
                                "settings-restore-cancel",
                                "Cancel",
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
                                "Restore and restart",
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
            .children(question)
            .children(rows)
            .into_any_element()
    }
}
