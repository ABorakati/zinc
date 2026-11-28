use gpui::{
    App, AppContext, Context, Div, ElementId, Entity, FontWeight, Hsla, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Window, div, px, rgb,
};
use zn_ui_state::{
    AppState, CardDensity, CiteEngine, GroupBy, InstalledPluginInfo, MenuAction, QuickSearchMode,
    ServiceStatus, SyncState, ToastKind, ViewMode,
};
use zn_ui_theme::{
    ButtonVariant, ColorSchemeId, FontChoice, TextInputEvent, ThemeMode, ThemeTokens, WhenExt,
    ZnTextInput, button, format_number, hot_call, icon, icon_button, parse_hex_color,
    toggle_switch, v_divider, with_alpha,
};

use crate::controls::{
    BadgeTone, choice_dropdown, choice_dropdown_str, group_heading, kbd_cap, segmented,
    setting_row, setting_row_block, status_badge,
};
use crate::sections::{
    ALL_SECTIONS, SectionId, SettingMeta, matching_settings_for_section, query_tokens,
    section_match_count, section_meta, shortcut_keys_for_setting, total_match_count,
};

const TEXT_SIZE_OPTIONS: &[(u32, &'static str)] = &[
    (12, "12px"),
    (13, "13px"),
    (14, "14px"),
    (15, "15px"),
];

const READER_ZOOM_OPTIONS: &[(&'static str, &'static str, Option<&'static str>)] = &[
    ("fit-width", "Fit width", Some("Fill viewer width")),
    ("fit-page", "Fit page", Some("Entire page visible")),
    ("100", "100%", Some("Actual size")),
    ("125", "125%", None),
    ("150", "150%", None),
];

const READER_APPEARANCE_OPTIONS: &[(&'static str, &'static str)] = &[
    ("normal", "Normal"),
    ("dark", "Dark"),
    ("sepia", "Sepia"),
];

const READER_SCROLL_OPTIONS: &[(&'static str, &'static str)] = &[
    ("vertical", "Vertical"),
    ("horizontal", "Horizontal"),
    ("wrapped", "Wrapped"),
];

const READER_SPREAD_OPTIONS: &[(&'static str, &'static str)] = &[
    ("none", "None"),
    ("odd", "Odd"),
    ("even", "Even"),
];

const CSL_STYLE_OPTIONS: &[(&'static str, &'static str, Option<&'static str>)] = &[
    ("apa", "APA 7th", Some("Author-date")),
    ("vancouver", "Vancouver", Some("Numeric")),
    ("chicago", "Chicago Author-Date", Some("Author-date")),
    ("ieee", "IEEE", Some("Numeric [1]")),
    ("harvard", "Harvard", Some("Author-date")),
];

const NATIVE_RUST_ENGINES: &[(&'static str, &'static str)] = &[
    ("zn-db", "SQLite library store, collections, tags, and attachments"),
    ("zn-search", "Full-text FTS5 indexing and saved-search query engine"),
    ("zn-cite", "Hayagriva native Rust CSL citation & bibliography formatter"),
    ("zn-notes", "HTML/Markdown rich note conversion and backlink indexing"),
    ("zn-pdf", "Native PDF rendering via Hayro with page caching"),
    ("zn-pdf-annot", "PDF highlight, underline, and sticky-note annotation store"),
];

#[derive(Clone)]
struct SettingsSnapshot {
    db_path: String,
    attachments_base_dir: Option<String>,
    is_demo: bool,
    total_items: i64,
    collections_count: usize,
    tags_count: usize,

    left_open: bool,
    right_open: bool,
    show_menubar: bool,
    library_section_open: bool,
    collections_section_open: bool,
    tags_section_open: bool,
    show_auto_tags: bool,

    qmode: QuickSearchMode,
    view_mode: ViewMode,
    card_density: CardDensity,
    show_card_tags: bool,
    show_card_star: bool,
    show_card_icons: bool,
    show_unread_dots: bool,
    group_by: GroupBy,

    settings_section: SectionId,
    settings_query: String,
    theme_mode: ThemeMode,
    color_scheme: ColorSchemeId,
    custom_accent: String,
    font_choice: FontChoice,
    base_font_size: f32,

    cite_engine: CiteEngine,
    cite_style: String,
    cite_preview_text: String,

    reader_default_zoom: String,
    reader_appearance: String,
    reader_scroll_mode: String,
    reader_spread_mode: String,
    reader_open_reading_view: bool,

    auto_attach_pdfs: bool,
    auto_tag: bool,
    openurl_resolver: String,
    sync_status: SyncState,
    plugins: Vec<InstalledPluginInfo>,
    service_status: ServiceStatus,
}

impl SettingsSnapshot {
    fn from_state(s: &AppState) -> Self {
        Self {
            db_path: s.db_path.clone(),
            attachments_base_dir: s.attachments_base_dir.clone(),
            is_demo: s.is_demo,
            total_items: s.total_items,
            collections_count: s.collections.len(),
            tags_count: s.tags.len(),
            left_open: s.left_open,
            right_open: s.right_open,
            show_menubar: s.show_menubar,
            library_section_open: s.library_section_open,
            collections_section_open: s.collections_section_open,
            tags_section_open: s.tags_section_open,
            show_auto_tags: s.show_auto_tags,
            qmode: s.qmode,
            view_mode: s.view_mode,
            card_density: s.card_density,
            show_card_tags: s.show_card_tags,
            show_card_star: s.show_card_star,
            show_card_icons: s.show_card_icons,
            show_unread_dots: s.show_unread_dots,
            group_by: s.group_by,
            settings_section: SectionId::from_str_or_default(&s.settings_section),
            settings_query: s.settings_query.clone(),
            theme_mode: s.theme_mode,
            color_scheme: s.color_scheme,
            custom_accent: s.custom_accent.clone(),
            font_choice: s.font_choice,
            base_font_size: s.base_font_size,
            cite_engine: s.cite_engine,
            cite_style: s.cite_style.clone(),
            cite_preview_text: s.cite_preview_text.clone(),
            reader_default_zoom: s.reader_default_zoom.clone(),
            reader_appearance: s.reader_appearance.clone(),
            reader_scroll_mode: s.reader_scroll_mode.clone(),
            reader_spread_mode: s.reader_spread_mode.clone(),
            reader_open_reading_view: s.reader_open_reading_view,
            auto_attach_pdfs: s.auto_attach_pdfs,
            auto_tag: s.auto_tag,
            openurl_resolver: s.openurl_resolver.clone(),
            sync_status: s.sync_status.clone(),
            plugins: s.plugins.plugins.clone(),
            service_status: s.service_status.clone(),
        }
    }
}

pub struct SettingsView {
    state: Entity<AppState>,
    search_input: Entity<ZnTextInput>,
    accent_input: Entity<ZnTextInput>,
    openurl_input: Entity<ZnTextInput>,
    open_dropdown: Option<&'static str>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let (initial_query, initial_accent, initial_openurl) = {
            let s = state.read(cx);
            (
                s.settings_query.clone(),
                s.custom_accent.clone(),
                s.openurl_resolver.clone(),
            )
        };

        let search_input = cx.new(|cx| {
            ZnTextInput::new("Search settings", cx)
                .with_value(initial_query)
                .with_transparent_bg()
                .with_font_size(13.0)
        });
        let accent_input = cx.new(|cx| {
            ZnTextInput::new("#rrggbb", cx)
                .with_value(initial_accent)
                .with_bordered()
                .with_font_size(12.5)
        });
        let openurl_input = cx.new(|cx| {
            ZnTextInput::new("https://library.example.edu/openurl/", cx)
                .with_value(initial_openurl)
                .with_bordered()
                .with_font_size(12.5)
        });

        let state_obs = cx.observe(&state, |_, _, cx| cx.notify());

        let search_sub = cx.subscribe(&search_input, |this, _, event: &TextInputEvent, cx| {
            match event {
                TextInputEvent::Changed(text) => {
                    let q = text.clone();
                    this.state.update(cx, |s, cx| {
                        s.settings_query = q;
                        cx.notify();
                    });
                    cx.notify();
                }
                TextInputEvent::Cancel => {
                    this.clear_search(cx);
                }
                TextInputEvent::Submit(_) => {}
            }
        });

        let accent_sub = cx.subscribe(&accent_input, |this, _, event: &TextInputEvent, cx| {
            match event {
                TextInputEvent::Changed(_) => cx.notify(),
                TextInputEvent::Submit(val) => {
                    this.commit_custom_accent(val.clone(), cx);
                }
                TextInputEvent::Cancel => {
                    let current = this.state.read(cx).custom_accent.clone();
                    this.accent_input.update(cx, |inp, cx| inp.set_text(current, cx));
                    cx.notify();
                }
            }
        });

        let openurl_sub = cx.subscribe(&openurl_input, |this, _, event: &TextInputEvent, cx| {
            match event {
                TextInputEvent::Changed(_) => cx.notify(),
                TextInputEvent::Submit(val) => {
                    this.commit_openurl(val.clone(), cx);
                }
                TextInputEvent::Cancel => {
                    let current = this.state.read(cx).openurl_resolver.clone();
                    this.openurl_input.update(cx, |inp, cx| inp.set_text(current, cx));
                    cx.notify();
                }
            }
        });

        Self {
            state,
            search_input,
            accent_input,
            openurl_input,
            open_dropdown: None,
            _subscriptions: vec![state_obs, search_sub, accent_sub, openurl_sub],
        }
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
        self.state.update(cx, |s, cx| {
            s.settings_query.clear();
            cx.notify();
        });
        cx.notify();
    }

    fn select_section(&mut self, id: SectionId, cx: &mut Context<Self>) {
        self.open_dropdown = None;
        self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
        self.state.update(cx, |s, cx| {
            s.settings_query.clear();
            s.settings_section = id.as_str().to_owned();
            cx.notify();
        });
        cx.notify();
    }

    fn toggle_dropdown(&mut self, id: &'static str, cx: &mut Context<Self>) {
        if self.open_dropdown == Some(id) {
            self.open_dropdown = None;
        } else {
            self.open_dropdown = Some(id);
        }
        cx.notify();
    }

    fn commit_custom_accent(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim();
        let normalized = if trimmed.starts_with('#') {
            trimmed.to_ascii_lowercase()
        } else {
            format!("#{}", trimmed.to_ascii_lowercase())
        };
        if parse_hex_color(&normalized).is_some() {
            self.accent_input
                .update(cx, |inp, cx| inp.set_text(normalized.clone(), cx));
            self.state.update(cx, |s, cx| {
                s.color_scheme = ColorSchemeId::Custom;
                s.custom_accent = normalized;
                s.apply_theme(cx);
            });
            cx.notify();
        } else {
            self.state.update(cx, |s, cx| {
                s.toast(
                    "Invalid hex colour",
                    Some("Enter a 6-digit hex colour such as #2f6fdc.".into()),
                    ToastKind::Error,
                    cx,
                );
            });
        }
    }

    fn commit_openurl(&mut self, raw: String, cx: &mut Context<Self>) {
        let cleaned = raw.trim().to_owned();
        self.openurl_input
            .update(cx, |inp, cx| inp.set_text(cleaned.clone(), cx));
        self.state.update(cx, |s, cx| {
            s.openurl_resolver = cleaned;
            s.toast("OpenURL resolver saved", None, ToastKind::Success, cx);
        });
        cx.notify();
    }

    fn reset_appearance(&mut self, cx: &mut Context<Self>) {
        self.open_dropdown = None;
        self.accent_input
            .update(cx, |inp, cx| inp.set_text("#2f6fdc", cx));
        self.state.update(cx, |s, cx| {
            s.theme_mode = ThemeMode::Light;
            s.color_scheme = ColorSchemeId::Paper;
            s.custom_accent = "#2f6fdc".into();
            s.font_choice = FontChoice::Inter;
            s.base_font_size = 13.0;
            s.apply_theme(cx);
            s.toast("Appearance reset to defaults", None, ToastKind::Info, cx);
        });
        cx.notify();
    }

    fn render_inner(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.global::<ThemeTokens>().clone();
        let snap = SettingsSnapshot::from_state(self.state.read(cx));
        let tokens = query_tokens(&snap.settings_query);
        let searching = !tokens.is_empty();
        let total_matches = if searching {
            total_match_count(&tokens)
        } else {
            0
        };

        let left_nav = self.render_left_nav(&snap, &tokens, searching, &theme, cx);
        let search_bar = self.render_search_bar(&snap, searching, total_matches, &theme, cx);
        let body = self.render_body(&snap, &tokens, searching, &theme, cx);

        div()
            .flex()
            .flex_row()
            .size_full()
            .min_w_0()
            .bg(theme.background)
            .font_family(theme.font_sans.clone())
            .text_color(theme.foreground)
            .child(left_nav)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(search_bar)
                    .child(body),
            )
    }

    fn render_left_nav(
        &self,
        snap: &SettingsSnapshot,
        tokens: &[String],
        searching: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut nav = div()
            .id("settings-left-nav")
            .w(px(208.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(2.))
            .border_r_1()
            .border_color(theme.border)
            .bg(theme.card)
            .p(px(8.))
            .overflow_y_scroll()
            .child(
                div().px(px(8.)).pt(px(4.)).pb(px(6.)).child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child("SETTINGS"),
                ),
            );

        let hover_bg = with_alpha(theme.accent, 0.6);

        for sec in ALL_SECTIONS {
            let count = if searching {
                Some(section_match_count(sec.id, tokens))
            } else {
                None
            };
            let dim = count == Some(0);
            let active = !searching && snap.settings_section == sec.id;
            let section_id = sec.id;

            let mut item = div()
                .id(SharedString::from(format!("settings-nav-{}", sec.id.as_str())))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .rounded(px(6.))
                .px(px(8.))
                .py(px(6.))
                .when(active, |d| d.bg(theme.accent))
                .when(dim, |d| d.opacity(0.4).cursor_default())
                .when(!dim, |d| {
                    d.cursor_pointer()
                        .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.select_section(section_id, cx);
                        }))
                })
                .child(icon(
                    sec.icon,
                    16.,
                    if active {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(13.5 * theme.scale))
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .child(sec.label),
                );

            if let Some(c) = count.filter(|&n| n > 0) {
                item = item.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(with_alpha(theme.primary, 0.15))
                        .px(px(6.))
                        .py(px(1.))
                        .child(
                            div()
                                .text_size(px(10. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary)
                                .whitespace_nowrap()
                                .child(c.to_string()),
                        ),
                );
            }

            nav = nav.child(item);
        }

        nav
    }

    fn render_search_bar(
        &self,
        snap: &SettingsSnapshot,
        searching: bool,
        total_matches: usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let has_query = !snap.settings_query.is_empty();

        let mut search_box = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .max_w(px(560.))
            .flex_1()
            .min_w_0()
            .h(px(30.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .px(px(8.))
            .child(icon("search", 14., theme.muted_foreground))
            .child(div().flex_1().min_w_0().child(self.search_input.clone()));

        if has_query {
            search_box = search_box.child(
                icon_button("settings-search-clear", "x", 22., 13., false, false, theme).on_click(
                    cx.listener(|this, _ev, _window, cx| {
                        this.clear_search(cx);
                    }),
                ),
            );
        }

        let mut bar = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .border_b_1()
            .border_color(theme.border)
            .px(px(24.))
            .py(px(10.))
            .child(search_box);

        if searching {
            let label = if total_matches == 1 {
                "1 setting".to_owned()
            } else {
                format!("{total_matches} settings")
            };
            bar = bar.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(label),
            );
        }

        bar
    }

    fn render_body(
        &self,
        snap: &SettingsSnapshot,
        tokens: &[String],
        searching: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let shown_sections: Vec<SectionId> = if searching {
            ALL_SECTIONS
                .iter()
                .filter(|s| section_match_count(s.id, tokens) > 0)
                .map(|s| s.id)
                .collect()
        } else {
            vec![snap.settings_section]
        };

        let mut container = div()
            .flex()
            .flex_col()
            .max_w(px(768.))
            .w_full();

        if shown_sections.is_empty() {
            container = container.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(12.))
                    .py(px(96.))
                    .child(icon(
                        "search",
                        32.,
                        with_alpha(theme.muted_foreground, 0.5),
                    ))
                    .child(
                        div()
                            .text_size(px(14. * theme.scale))
                            .text_color(theme.foreground)
                            .child(format!(
                                "No settings match \"{}\"",
                                snap.settings_query.trim()
                            )),
                    )
                    .child(
                        button(
                            "settings-clear-empty",
                            "Clear search",
                            None,
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.clear_search(cx);
                        })),
                    ),
            );
        } else {
            for sec_id in shown_sections {
                let rows = matching_settings_for_section(sec_id, tokens);
                if rows.is_empty() {
                    continue;
                }
                let meta = section_meta(sec_id);
                let card = self.render_section_card(&rows, snap, theme, cx);

                container = container.child(
                    div()
                        .flex()
                        .flex_col()
                        .pt(px(24.))
                        .w_full()
                        .child(
                            div()
                                .text_size(px(16. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(meta.label),
                        )
                        .child(
                            div()
                                .mt(px(2.))
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(meta.description),
                        )
                        .child(card),
                );
            }
        }

        div()
            .id("settings-scroll-body")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(24.))
            .pb(px(96.))
            .items_center()
            .child(container)
    }

    fn render_section_card(
        &self,
        rows: &[&'static SettingMeta],
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut card = div()
            .mt(px(8.))
            .w_full()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.card)
            .px(px(16.));

        let mut last_group: Option<&'static str> = None;

        for (idx, meta) in rows.iter().enumerate() {
            if meta.group != last_group {
                if let Some(group_name) = meta.group {
                    card = card.child(group_heading(group_name, theme));
                }
                last_group = meta.group;
            }
            let next_same_group = rows
                .get(idx + 1)
                .is_some_and(|next| next.group == meta.group);
            let is_last = !next_same_group;

            card = card.child(self.render_setting_row(meta, is_last, snap, theme, cx));
        }

        card
    }

    fn render_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = self.state.clone();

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
            "appearance.scheme" => {
                let ctrl = self.render_scheme_picker(snap, theme, cx).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.font" => {
                let ctrl = self.render_font_picker(snap, theme, cx).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.size" => {
                let current_sz = (snap.base_font_size.round() as u32).clamp(12, 15);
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
                            cx.notify();
                        });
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
                            Some("FTS5 PDF text"),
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
                let ctrl = toggle_switch("settings-unread-dots", snap.show_unread_dots, theme)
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
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(380.)).child(self.openurl_input.clone()));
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
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.commit_openurl(to_commit.clone(), cx);
                        })),
                    );
                }
                setting_row_block(meta.label, meta.description, last, row.into_any_element(), theme)
            }
            "general.auto_attach_pdfs" => {
                let ctrl = toggle_switch("settings-auto-attach-pdfs", snap.auto_attach_pdfs, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.auto_attach_pdfs = !s.auto_attach_pdfs;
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
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== SIDEBARS ========================
            "sidebars.library" => {
                let ctrl =
                    toggle_switch("settings-sidebar-library", snap.library_section_open, theme)
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.library_section_open = !s.library_section_open;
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
                            s.tags_section_open = !s.tags_section_open;
                            cx.notify();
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
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "sidebars.reset" => {
                let ctrl = button(
                    "settings-sidebars-reset",
                    "Reset",
                    None,
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.left_open = true;
                        s.right_open = true;
                        s.library_section_open = true;
                        s.collections_section_open = true;
                        s.tags_section_open = true;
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
                    snap.card_density,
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
            "layout.card_tags" => {
                let ctrl = toggle_switch("settings-card-tags", snap.show_card_tags, theme)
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
                let ctrl = toggle_switch("settings-card-star", snap.show_card_star, theme)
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
                let ctrl = toggle_switch("settings-card-icons", snap.show_card_icons, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_card_icons = !s.show_card_icons;
                            cx.notify();
                        });
                    })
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
                        s.collections_fraction = 0.62;
                        s.view_mode = ViewMode::Cards;
                        s.card_density = CardDensity::Comfortable;
                        s.show_card_tags = true;
                        s.show_card_star = true;
                        s.show_card_icons = true;
                        s.save_prefs_now();
                        s.toast("Layout reset", None, ToastKind::Success, cx);
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== READER ========================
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
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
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
                        cx.notify();
                    });
                })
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
                        s.toast("Reader defaults restored", None, ToastKind::Info, cx);
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== CITE ========================
            "cite.engine" => {
                let ctrl = self.render_cite_engine_cards(snap, theme).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "cite.style" => {
                let is_open = self.open_dropdown == Some("cite_style");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let ctrl = choice_dropdown_str(
                    "settings-cite-style-dd",
                    210.,
                    &snap.cite_style,
                    CSL_STYLE_OPTIONS,
                    is_open,
                    theme,
                    move |_window, cx| {
                        view_toggle.update(cx, |this, cx| this.toggle_dropdown("cite_style", cx));
                    },
                    move |val, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.cite_style = val.to_owned();
                            s.refresh_cite_preview();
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
            "cite.preview" => {
                let ctrl = self.render_cite_preview(snap, theme).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== SYNC ========================
            "sync.account" => {
                let connected_user = snap
                    .service_status
                    .zotero_username
                    .as_deref()
                    .filter(|u| !u.trim().is_empty());
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .child(if let Some(user) = connected_user {
                        status_badge(format!("Signed in · {user}"), BadgeTone::Success, theme)
                    } else {
                        status_badge("Not signed in", BadgeTone::Muted, theme)
                    })
                    .child(
                        button(
                            "settings-zotero-signin",
                            if connected_user.is_some() {
                                "Account settings…"
                            } else {
                                "Sign in to Zotero…"
                            },
                            Some("cloud"),
                            if connected_user.is_some() {
                                ButtonVariant::Outline
                            } else {
                                ButtonVariant::Primary
                            },
                            28.,
                            theme,
                        )
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.run_menu_action(MenuAction::OpenZoteroSignIn, cx);
                            });
                        }),
                    )
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "sync.status" => {
                let (badge_label, tone) = match &snap.sync_status {
                    SyncState::Idle => ("Ready".to_owned(), BadgeTone::Muted),
                    SyncState::Syncing => ("Syncing…".to_owned(), BadgeTone::Primary),
                    SyncState::Synced(msg) => (msg.clone(), BadgeTone::Success),
                    SyncState::Error(err) => (err.clone(), BadgeTone::Error),
                };
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .child(status_badge(badge_label, tone, theme))
                    .child(
                        button(
                            "settings-sync-now",
                            "Sync Now",
                            Some("refresh-cw"),
                            ButtonVariant::Primary,
                            28.,
                            theme,
                        )
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.run_menu_action(MenuAction::SyncNow, cx);
                            });
                        }),
                    )
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "sync.webdav" => {
                let webdav = snap
                    .service_status
                    .webdav_url
                    .as_deref()
                    .filter(|u| !u.trim().is_empty());
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .rounded(px(6.))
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
                            .child(icon("server", 14., theme.muted_foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .font_family(if webdav.is_some() {
                                        theme.font_mono.clone()
                                    } else {
                                        theme.font_sans.clone()
                                    })
                                    .text_size(px(12. * theme.scale))
                                    .text_color(if webdav.is_some() {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(
                                        webdav
                                            .unwrap_or(
                                                "Not configured — using Zotero file storage",
                                            )
                                            .to_owned(),
                                    ),
                            ),
                    )
                    .child(
                        button(
                            "settings-sync-webdav-config",
                            "Configure…",
                            None,
                            ButtonVariant::Outline,
                            26.,
                            theme,
                        )
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.run_menu_action(MenuAction::OpenZoteroSignIn, cx);
                            });
                        }),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "sync.engine" => {
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(status_badge("zn-sync (Native)", BadgeTone::Primary, theme))
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== FILES & STORAGE ========================
            "files.database" => {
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
                    .rounded(px(6.))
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
                                status_badge("In-memory demo", BadgeTone::Warning, theme)
                            } else {
                                status_badge("SQLite WAL", BadgeTone::Success, theme)
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(stats),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "files.attachments" => {
                let path_text = snap
                    .attachments_base_dir
                    .clone()
                    .unwrap_or_else(|| "In memory (demo session — no files written to disk)".into());
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(8.))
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
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== PLUGINS ========================
            "plugins.runtime" => {
                let aot_ready = snap.service_status.wasmtime_ready;
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(if aot_ready {
                        status_badge("Wasmtime 50 AOT Ready", BadgeTone::Success, theme)
                    } else {
                        status_badge("Wasmtime 50 Standby", BadgeTone::Muted, theme)
                    })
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
                let ctrl = self.render_plugins_list(snap, theme).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== INTEGRATIONS ========================
            "integrations.services" => {
                let ctrl = self
                    .render_local_services_card(snap, theme)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.browser" => {
                let port = snap.service_status.connector_port;
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(if snap.service_status.connector_running {
                        status_badge(
                            format!("Listening on 127.0.0.1:{port}"),
                            BadgeTone::Success,
                            theme,
                        )
                    } else {
                        status_badge(format!("Port {port} Offline"), BadgeTone::Muted, theme)
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.word" => {
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(status_badge("Word Add-in Ready", BadgeTone::Success, theme))
                    .child(status_badge("LibreOffice Planned", BadgeTone::Muted, theme))
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.mcp" => {
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(if snap.service_status.mcp_enabled {
                        status_badge("MCP Active", BadgeTone::Success, theme)
                    } else {
                        status_badge("MCP Available", BadgeTone::Primary, theme)
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== SHORTCUTS ========================
            id if id.starts_with("shortcuts.") => {
                let keys = shortcut_keys_for_setting(id);
                let ctrl = kbd_cap(keys, theme).into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== UPDATES ========================
            "updates.version" => {
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child("Zinc 0.1.0 — Pure Rust GPUI + Subsecond"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child("GPUI 0.2.2 · Rust Edition 2024"),
                    )
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "updates.check" => {
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(status_badge("Up to date", BadgeTone::Success, theme))
                    .child(
                        button(
                            "settings-updates-check",
                            "Check now",
                            Some("download"),
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.toast(
                                    "Zinc 0.1.0 is up to date",
                                    Some("Running Pure Rust GPUI + Subsecond build.".into()),
                                    ToastKind::Success,
                                    cx,
                                );
                            });
                        }),
                    )
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== EXPERIMENTAL ========================
            "experimental.hot_reload" => {
                let ctrl = status_badge("Active (subsecond)", BadgeTone::Success, theme)
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "experimental.engines" => {
                let ctrl = self.render_engines_list(theme).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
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

    fn render_scheme_picker(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = self.state.clone();
        let active_scheme = snap.color_scheme;

        let mut swatch_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(4.));

        for &scheme in ColorSchemeId::ALL {
            let dot_color: Hsla = rgb(scheme.swatch_hex(theme.dark)).into();
            let active = active_scheme == scheme;
            let st = state.clone();
            swatch_row = swatch_row.child(render_swatch(
                SharedString::from(format!("settings-swatch-{}", scheme.id_str())),
                dot_color,
                active,
                theme,
                move |_window, cx| {
                    st.update(cx, |s, cx| {
                        s.color_scheme = scheme;
                        s.apply_theme(cx);
                    });
                },
            ));
        }

        let custom_color =
            parse_hex_color(&snap.custom_accent).unwrap_or_else(|| rgb(0x2F6FDC).into());
        let custom_active = active_scheme == ColorSchemeId::Custom;
        let st_custom = state.clone();

        swatch_row = swatch_row
            .child(div().mx(px(4.)).child(v_divider(20., theme)))
            .child(render_swatch(
                "settings-swatch-custom",
                custom_color,
                custom_active,
                theme,
                move |_window, cx| {
                    st_custom.update(cx, |s, cx| {
                        s.color_scheme = ColorSchemeId::Custom;
                        s.apply_theme(cx);
                    });
                },
            ))
            .child(
                div()
                    .ml(px(2.))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("Custom"),
            );

        let mut col = div().flex().flex_col().gap(px(8.)).child(swatch_row);

        if custom_active {
            let draft = self.accent_input.read(cx).text().to_owned();
            let dirty = draft.trim().to_ascii_lowercase() != snap.custom_accent.to_ascii_lowercase();
            let mut input_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(div().w(px(140.)).child(self.accent_input.clone()));
            if dirty {
                let to_commit = draft;
                input_row = input_row.child(
                    button(
                        "settings-accent-apply",
                        "Apply",
                        None,
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.commit_custom_accent(to_commit.clone(), cx);
                    })),
                );
            }
            col = col.child(input_row);
        }

        col.child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(format!(
                    "{} · accent applied live to buttons, selection, and focus rings.",
                    active_scheme.label()
                )),
        )
    }

    fn render_font_picker(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_open = self.open_dropdown == Some("font_choice");
        let hover_bg = theme.accent;
        let state = self.state.clone();

        let trigger = div()
            .id("settings-font-dd")
            .flex()
            .flex_row()
            .h(px(28.))
            .w(px(210.))
            .items_center()
            .justify_between()
            .gap(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(if is_open { theme.ring } else { theme.input })
            .bg(theme.background)
            .px(px(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(with_alpha(hover_bg, 0.55)))
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.toggle_dropdown("font_choice", cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(13. * theme.scale))
                    .text_color(theme.foreground)
                    .child(snap.font_choice.label()),
            )
            .child(icon("chevrons-up-down", 14., theme.muted_foreground));

        let mut picker = div().flex().flex_col().items_start().gap(px(8.)).child(trigger);

        if is_open {
            let mut menu = div()
                .w(px(230.))
                .flex()
                .flex_col()
                .gap(px(1.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .p(px(4.))
                .shadow(theme.raised_shadow());

            for (idx, &choice) in FontChoice::ALL.iter().enumerate() {
                let active = choice == snap.font_choice;
                let st = state.clone();
                menu = menu.child(
                    div()
                        .id(SharedString::from(format!("settings-font-opt-{idx}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(6.))
                        .px(px(8.))
                        .py(px(5.))
                        .cursor_pointer()
                        .when(active, |d| d.bg(theme.accent))
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            st.update(cx, |s, cx| {
                                s.font_choice = choice;
                                s.apply_theme(cx);
                            });
                            this.open_dropdown = None;
                            cx.notify();
                        }))
                        .child(if active {
                            icon("check", 13., theme.primary).into_any_element()
                        } else {
                            div().size(px(13.)).flex_none().into_any_element()
                        })
                        .child(
                            div()
                                .font_family(choice.family())
                                .text_size(px(12.5 * theme.scale))
                                .font_weight(if active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(theme.popover_foreground)
                                .whitespace_nowrap()
                                .child(choice.label()),
                        ),
                );
            }
            picker = picker.child(menu);
        }

        // Exact font preview box from appearance.tsx
        picker.child(
            div()
                .max_w(px(560.))
                .w_full()
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted)
                .px(px(10.))
                .py(px(8.))
                .child(
                    div()
                        .font_family(theme.font_sans.clone())
                        .text_size(px(13.5 * theme.scale))
                        .text_color(theme.foreground)
                        .child("The quick brown fox jumps over the lazy dog. Borakati et al., 2026 — 0123456789"),
                ),
        )
    }

    fn render_cite_engine_cards(&self, snap: &SettingsSnapshot, theme: &ThemeTokens) -> Div {
        let state_citeproc = self.state.clone();
        let state_hayagriva = self.state.clone();
        let is_citeproc = snap.cite_engine == CiteEngine::Citeproc;
        let is_hayagriva = snap.cite_engine == CiteEngine::Hayagriva;
        let hover_border = with_alpha(theme.primary, 0.5);

        let make_card = |id: &'static str,
                         title: &'static str,
                         badge_text: &'static str,
                         badge_tone: BadgeTone,
                         summary: &'static str,
                         active: bool,
                         on_select: Box<dyn Fn(&mut Window, &mut App) + 'static>| {
            div()
                .id(id)
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(6.))
                .rounded(px(8.))
                .border_1()
                .p(px(12.))
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(theme.primary_tint)
                        .border_color(theme.primary_line)
                        .shadow(theme.sm_shadow())
                })
                .when(!active, |d| {
                    d.bg(theme.background)
                        .border_color(theme.border)
                        .hover(move |s| s.border_color(hover_border))
                })
                .on_click(move |_ev, window, cx| on_select(window, cx))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .child(if active {
                                    icon("circle-check", 14., theme.primary).into_any_element()
                                } else {
                                    div()
                                        .size(px(14.))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(theme.border)
                                        .flex_none()
                                        .into_any_element()
                                })
                                .child(
                                    div()
                                        .text_size(px(13. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if active {
                                            theme.primary_deep
                                        } else {
                                            theme.foreground
                                        })
                                        .whitespace_nowrap()
                                        .child(title),
                                ),
                        ),
                )
                .child(status_badge(badge_text, badge_tone, theme))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(summary),
                )
        };

        div()
            .flex()
            .flex_row()
            .gap(px(10.))
            .w_full()
            .child(make_card(
                "settings-cite-engine-citeproc",
                "citeproc-js (QuickJS-NG)",
                "Default · Native QuickJS-NG",
                BadgeTone::Primary,
                "Full Zotero CSL 1.0.2 compatibility running in-process via embedded QuickJS-NG.",
                is_citeproc,
                Box::new(move |_window, cx| {
                    state_citeproc.update(cx, |s, cx| {
                        s.cite_engine = CiteEngine::Citeproc;
                        s.refresh_cite_preview();
                        s.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
            .child(make_card(
                "settings-cite-engine-hayagriva",
                "Hayagriva (Rust)",
                "Fast pure-Rust",
                BadgeTone::Success,
                "Zero-overhead pure-Rust CSL engine for instantaneous formatting across large libraries.",
                is_hayagriva,
                Box::new(move |_window, cx| {
                    state_hayagriva.update(cx, |s, cx| {
                        s.cite_engine = CiteEngine::Hayagriva;
                        s.refresh_cite_preview();
                        s.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
    }

    fn render_cite_preview(&self, snap: &SettingsSnapshot, theme: &ThemeTokens) -> Div {
        let (in_text, sample_bibliography) = format_sample_citation(&snap.cite_style);
        let bibliography = if snap.cite_preview_text.trim().is_empty() {
            sample_bibliography.to_owned()
        } else {
            snap.cite_preview_text.clone()
        };
        let style_label = CSL_STYLE_OPTIONS
            .iter()
            .find(|(id, _, _)| *id == snap.cite_style)
            .map(|(_, label, _)| *label)
            .unwrap_or("APA 7th");

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .p(px(12.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(format!("{} · {}", style_label, snap.cite_engine.label())),
                    )
                    .child(status_badge(
                        match snap.cite_engine {
                            CiteEngine::Citeproc => "Default · QuickJS-NG",
                            CiteEngine::Hayagriva => "Fast pure-Rust",
                        },
                        match snap.cite_engine {
                            CiteEngine::Citeproc => BadgeTone::Primary,
                            CiteEngine::Hayagriva => BadgeTone::Success,
                        },
                        theme,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("In-text citation"),
                    )
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .text_color(theme.foreground)
                            .child(format!(
                                "Native GPU rendering eliminates layout thrashing in large reference libraries {}.",
                                in_text
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Bibliography entry"),
                    )
                    .child(
                        div()
                            .font_family(theme.font_title.clone())
                            .text_size(px(13. * theme.scale))
                            .text_color(theme.foreground)
                            .child(bibliography),
                    ),
            )
    }

    fn render_plugins_list(&self, snap: &SettingsSnapshot, theme: &ThemeTokens) -> Div {
        let mut list = div().flex().flex_col().gap(px(8.)).w_full();
        if snap.plugins.is_empty() {
            return list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(10.))
                    .child(icon("puzzle", 14., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("No WebAssembly plugins installed yet."),
                    ),
            );
        }

        for (idx, plugin) in snap.plugins.iter().enumerate() {
            let state = self.state.clone();
            let pid = plugin.id.clone();

            let mut title_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .text_size(px(13. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(plugin.name.clone()),
                )
                .child(status_badge(
                    format!("v{}", plugin.version),
                    BadgeTone::Muted,
                    theme,
                ));

            if plugin.aot_cached {
                title_row =
                    title_row.child(status_badge("AOT .cwasm", BadgeTone::Primary, theme));
            }

            let mut card = div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .px(px(12.))
                .py(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(title_row)
                        .child(
                            toggle_switch(("settings-plugin-toggle", idx), plugin.enabled, theme)
                                .on_click(move |_ev, _window, cx| {
                                    state.update(cx, |s, cx| {
                                        s.toggle_plugin_enabled(&pid, cx);
                                    });
                                }),
                        ),
                );

            if !plugin.description.is_empty() {
                card = card.child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(plugin.description.clone()),
                );
            }

            if !plugin.permissions.is_empty() {
                let mut perms = div().flex().flex_row().flex_wrap().gap(px(4.));
                for perm in &plugin.permissions {
                    perms = perms.child(status_badge(perm.clone(), BadgeTone::Muted, theme));
                }
                card = card.child(perms);
            }

            list = list.child(card);
        }

        list
    }

    fn render_local_services_card(&self, snap: &SettingsSnapshot, theme: &ThemeTokens) -> Div {
        let svc = &snap.service_status;
        let rows: Vec<(&str, String, String, BadgeTone)> = vec![
            (
                "Connector HTTP server",
                format!("127.0.0.1:{} (Zotero Connector protocol)", svc.connector_port),
                if svc.connector_running {
                    format!("Running :{}", svc.connector_port)
                } else {
                    format!("Stopped :{}", svc.connector_port)
                },
                if svc.connector_running {
                    BadgeTone::Success
                } else {
                    BadgeTone::Muted
                },
            ),
            (
                "MCP server",
                "Local Model Context Protocol server for AI assistants".into(),
                if svc.mcp_enabled {
                    "Enabled".into()
                } else {
                    "Standby".into()
                },
                if svc.mcp_enabled {
                    BadgeTone::Success
                } else {
                    BadgeTone::Muted
                },
            ),
            (
                "Zotero translators",
                "Indexed web, import, and export translators".into(),
                format!("{} indexed", format_number(svc.translator_count as i64)),
                if svc.translator_count > 0 {
                    BadgeTone::Primary
                } else {
                    BadgeTone::Muted
                },
            ),
            (
                "citeproc-js (QuickJS-NG)",
                "Embedded QuickJS-NG CSL 1.0.2 citation runtime".into(),
                if svc.citeproc_ready {
                    "Ready".into()
                } else {
                    "Standby".into()
                },
                if svc.citeproc_ready {
                    BadgeTone::Success
                } else {
                    BadgeTone::Muted
                },
            ),
            (
                "Wasmtime 50 AOT",
                "Precompiled .cwasm WebAssembly plugin host".into(),
                if svc.wasmtime_ready {
                    "Ready".into()
                } else {
                    "Standby".into()
                },
                if svc.wasmtime_ready {
                    BadgeTone::Success
                } else {
                    BadgeTone::Muted
                },
            ),
        ];

        let mut grid = div().flex().flex_col().gap(px(6.)).w_full();
        for (name, desc, badge, tone) in rows {
            grid = grid.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .px(px(10.))
                    .py(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .flex_1()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(desc),
                            ),
                    )
                    .child(status_badge(badge, tone, theme)),
            );
        }
        grid
    }

    fn render_engines_list(&self, theme: &ThemeTokens) -> Div {
        let mut grid = div().flex().flex_col().gap(px(6.)).w_full();
        for &(crate_name, summary) in NATIVE_RUST_ENGINES {
            grid = grid.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .px(px(10.))
                    .py(px(7.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(12. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.primary)
                                    .whitespace_nowrap()
                                    .child(crate_name),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(summary),
                            ),
                    )
                    .child(status_badge("Linked", BadgeTone::Success, theme)),
            );
        }
        grid
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

fn render_swatch(
    id: impl Into<ElementId>,
    dot_color: Hsla,
    active: bool,
    theme: &ThemeTokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover_border = theme.input;
    let check_color: Hsla = rgb(0xFFFFFF).into();

    div()
        .id(id)
        .flex()
        .size(px(28.))
        .items_center()
        .justify_center()
        .rounded_full()
        .border_2()
        .border_color(if active {
            theme.foreground
        } else {
            Hsla::transparent_black()
        })
        .cursor_pointer()
        .when(!active, |d| d.hover(move |s| s.border_color(hover_border)))
        .on_click(move |_ev, window, cx| on_click(window, cx))
        .child(
            div()
                .flex()
                .size(px(20.))
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(dot_color)
                .when(active, |d| d.child(icon("check", 12., check_color))),
        )
}

fn format_sample_citation(style: &str) -> (&'static str, &'static str) {
    match style {
        "vancouver" => (
            "(1)",
            "1. Borakati A, Patel R, Chen L. High-throughput native reference management for systematic reviews. Journal of Scholarly Systems. 2026;14(2):112-128. doi:10.1000/jss.2026.014.",
        ),
        "chicago" => (
            "(Borakati, Patel, and Chen 2026)",
            "Borakati, Aditya, Riya Patel, and Lin Chen. 2026. \"High-Throughput Native Reference Management for Systematic Reviews.\" Journal of Scholarly Systems 14 (2): 112–28. https://doi.org/10.1000/jss.2026.014.",
        ),
        "ieee" => (
            "[1]",
            "[1] A. Borakati, R. Patel, and L. Chen, \"High-throughput native reference management for systematic reviews,\" Journal of Scholarly Systems, vol. 14, no. 2, pp. 112–128, 2026, doi: 10.1000/jss.2026.014.",
        ),
        "harvard" => (
            "(Borakati et al., 2026)",
            "Borakati, A., Patel, R. and Chen, L. (2026) 'High-throughput native reference management for systematic reviews', Journal of Scholarly Systems, 14(2), pp. 112–128. doi:10.1000/jss.2026.014.",
        ),
        _ => (
            "(Borakati et al., 2026)",
            "Borakati, A., Patel, R., & Chen, L. (2026). High-throughput native reference management for systematic reviews. Journal of Scholarly Systems, 14(2), 112–128. https://doi.org/10.1000/jss.2026.014",
        ),
    }
}
