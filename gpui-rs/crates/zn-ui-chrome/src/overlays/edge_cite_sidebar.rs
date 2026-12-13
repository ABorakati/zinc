//! Samsung Edge-Panel-style floating citation pull tab (`EdgeCiteHandleView`) and slide-out
//! right-edge citation sidebar (`EdgeCiteSidebarView`).
//!
//! Both views are pure GPUI + `ThemeTokens` and compile cleanly on desktop and `wasm32`.

use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px,
};
use zn_ui_state::{
    AppState, ItemSummary, UniversalCiteFormat, UniversalCiteItem, format_latex_cluster,
    format_pandoc_cluster, format_scannable_cluster,
};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, button, icon, item_type_icon,
    with_alpha,
};

use super::integration_dialog::{
    ClusterItem, filter_library_items, first_creator_short, item_citation_key, truncate_chars,
};

/// Width (logical px) of the slim right-edge pull tab handle.
pub const EDGE_CITE_HANDLE_W: f32 = 22.0;
/// Height (logical px) of the slim right-edge pull tab handle.
pub const EDGE_CITE_HANDLE_H: f32 = 96.0;
/// Width (logical px) of the expanded right-edge floating citation sidebar.
pub const EDGE_CITE_SIDEBAR_W: f32 = 380.0;

/// Slim always-on pull tab docked to the right edge of the screen.
///
/// Clicking the tab opens [`EdgeCiteSidebarView`] via `AppState::set_edge_cite_sidebar_open(true)`.
pub struct EdgeCiteHandleView {
    state: Entity<AppState>,
}

impl EdgeCiteHandleView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_this, _state, cx| {
            zn_ui_theme::hot_call(|| cx.notify());
        })
        .detach();
        Self { state }
    }
}

impl Render for EdgeCiteHandleView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        zn_ui_theme::hot_call(|| {
            let theme = cx.global::<ThemeTokens>().clone();
            let base_bg = with_alpha(theme.popover, theme.floating_surface_alpha());
            let hover_bg = with_alpha(theme.primary_soft, 0.96);
            let border_col = theme.primary_line;
            let hover_border = theme.primary;
            let grip_col = theme.primary;
            let chevron_col = theme.primary_deep;

            div()
                .id("edge-cite-handle-tab")
                .debug_selector(|| "edge-cite-handle-tab".into())
                .size_full()
                .min_w(px(EDGE_CITE_HANDLE_W))
                .min_h(px(EDGE_CITE_HANDLE_H))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(5.))
                .rounded_l(px(theme.radius_panel))
                .border_l_1()
                .border_t_1()
                .border_b_1()
                .border_color(border_col)
                .bg(base_bg)
                .shadow(theme.card_shadow())
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).border_color(hover_border))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.set_edge_cite_sidebar_open(true, cx);
                    });
                }))
                .child(div().w(px(3.)).h(px(28.)).rounded_full().bg(grip_col))
                .child(icon("chevron-left", 12., chevron_col))
                .into_any_element()
        })
    }
}

/// Floating right-edge citation sidebar with instant search, format pills, multi-item cluster
/// copying, and inline 1-click copy.
///
/// When unpinned, copying flashes a brief `"Copied!"` banner (~320ms) and collapses back to the
/// right-edge pull tab. When pinned, copying flashes `"Copied!"`, clears the query and cluster,
/// and keeps the sidebar open for rapid sequential citations.
pub struct EdgeCiteSidebarView {
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    search_input: Entity<ZnTextInput>,
    format: UniversalCiteFormat,
    cluster: Vec<ClusterItem>,
    copied_flash: Option<String>,
    copied_flash_seq: u64,
    last_copied: Option<String>,
    needs_input_focus: bool,
    was_open: bool,
    cached_query: String,
    cached_items_rev: u64,
    cached_items_len: usize,
    cached_matches: Vec<ItemSummary>,
}

impl EdgeCiteSidebarView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let search_input = cx.new(|cx| {
            ZnTextInput::new("Search library to cite…", cx)
                .with_bordered()
                .with_font_size(12.5)
        });

        let (initial_format, initial_open) = {
            let st = state.read(cx);
            (
                st.effective_universal_picker_format(),
                st.edge_cite_sidebar_open,
            )
        };

        cx.observe(&state, |this, state_entity, cx| {
            zn_ui_theme::hot_call(|| {
                let (effective_fmt, is_open) = {
                    let st = state_entity.read(cx);
                    (
                        st.effective_universal_picker_format(),
                        st.edge_cite_sidebar_open,
                    )
                };
                if this.format != effective_fmt {
                    this.format = effective_fmt;
                }
                if is_open && !this.was_open {
                    this.needs_input_focus = true;
                    this.copied_flash = None;
                }
                this.was_open = is_open;
                cx.notify();
            });
        })
        .detach();

        cx.subscribe(&search_input, |this, _input, event: &TextInputEvent, cx| {
            zn_ui_theme::hot_call(|| match event {
                TextInputEvent::Changed(_) => cx.notify(),
                TextInputEvent::Cancel => this.handle_escape(cx),
                TextInputEvent::Submit(_) => {
                    let query = this.search_input.read(cx).text().to_owned();
                    if !query.trim().is_empty() || this.cluster.is_empty() {
                        let next_match = {
                            let st = this.state.read(cx);
                            let filtered = filter_library_items(&st.items, &query, false);
                            filtered
                                .iter()
                                .find(|item| {
                                    !this
                                        .cluster
                                        .iter()
                                        .any(|c| c.key.as_deref() == Some(item.key.as_str()))
                                })
                                .or_else(|| filtered.first())
                                .copied()
                                .cloned()
                        };
                        if let Some(item) = next_match {
                            this.add_library_item(&item, cx);
                            this.search_input.update(cx, |inp, cx| inp.set_text("", cx));
                            cx.notify();
                        }
                    } else {
                        this.copy_cluster(cx);
                    }
                }
            })
        })
        .detach();

        Self {
            state,
            focus_handle,
            search_input,
            format: initial_format,
            cluster: Vec::new(),
            copied_flash: None,
            copied_flash_seq: 0,
            last_copied: None,
            needs_input_focus: initial_open,
            was_open: initial_open,
            cached_query: String::new(),
            cached_items_rev: u64::MAX,
            cached_items_len: usize::MAX,
            cached_matches: Vec::new(),
        }
    }

    pub fn input_focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_input.read(cx).focus_handle(cx)
    }

    pub fn set_search_query_for_test(
        &mut self,
        q: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search_input.update(cx, |inp, cx| {
            inp.set_text(q.to_owned(), cx);
        });
        cx.notify();
    }

    pub fn last_copied_for_test(&self) -> Option<&str> {
        self.last_copied.as_deref()
    }

    pub fn format_for_test(&self) -> UniversalCiteFormat {
        self.format
    }

    fn set_format(&mut self, format: UniversalCiteFormat, cx: &mut Context<Self>) {
        self.format = format;
        self.state.update(cx, |st, cx| {
            st.set_universal_picker_last_format(format, cx);
        });
        cx.notify();
    }

    fn handle_escape(&mut self, cx: &mut Context<Self>) {
        if self.state.read(cx).universal_picker_pinned {
            self.cluster.clear();
            self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
            cx.notify();
        } else {
            self.state.update(cx, |st, cx| {
                st.set_edge_cite_sidebar_open(false, cx);
            });
        }
    }

    fn add_library_item(&mut self, item: &ItemSummary, cx: &mut Context<Self>) {
        if self
            .cluster
            .iter()
            .any(|c| c.key.as_deref() == Some(item.key.as_str()))
        {
            return;
        }
        self.cluster.push(ClusterItem {
            key: Some(item.key.clone()),
            existing_idx: None,
            title: item.title.clone(),
            creators: item.creators_summary.clone(),
            year: item.year.map(|y| y.to_string()).unwrap_or_default(),
            citation_key: item_citation_key(item),
            locator: String::new(),
            label: "page".to_owned(),
            prefix: String::new(),
            suffix: String::new(),
            suppress_author: false,
            author_only: false,
        });
        cx.notify();
    }

    fn remove_cluster_item(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.cluster.len() {
            self.cluster.remove(idx);
            cx.notify();
        }
    }

    fn cluster_universal_items(&self) -> Vec<UniversalCiteItem> {
        self.cluster
            .iter()
            .map(|c| {
                let id = c.key.clone().unwrap_or_default();
                let citekey = c
                    .citation_key
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| id.clone());
                let author = if !c.creators.trim().is_empty() {
                    first_creator_short(&c.creators)
                } else {
                    String::new()
                };
                UniversalCiteItem {
                    id,
                    citekey,
                    author,
                    year: c.year.trim().to_owned(),
                    locator: None,
                    label: None,
                    prefix: None,
                    suffix: None,
                    suppress_author: false,
                    author_only: false,
                }
            })
            .collect()
    }

    fn live_preview(&self, style_label: &str, latex_command: &str) -> Option<String> {
        if self.cluster.is_empty() {
            return None;
        }
        let items = self.cluster_universal_items();
        let style = if style_label.trim().is_empty() {
            "APA"
        } else {
            style_label
        };
        Some(match self.format {
            UniversalCiteFormat::Latex => format_latex_cluster(&items, latex_command),
            UniversalCiteFormat::Pandoc => format_pandoc_cluster(&items),
            UniversalCiteFormat::Scannable => format_scannable_cluster(&items),
            UniversalCiteFormat::Formatted => {
                format!("Rich HTML + plain text in-text citation ({style} style)")
            }
            UniversalCiteFormat::Bibliography => {
                format!("Rich HTML + plain text bibliography entry ({style} style)")
            }
        })
    }

    fn copy_cluster_or_top_match(&mut self, cx: &mut Context<Self>) {
        if !self.cluster.is_empty() {
            self.copy_cluster(cx);
            return;
        }
        if let Some(first) = self.cached_matches.first().cloned() {
            self.copy_single_item(&first, cx);
        }
    }

    fn copy_cluster(&mut self, cx: &mut Context<Self>) {
        if self.cluster.is_empty() {
            return;
        }
        let items = self.cluster_universal_items();
        self.copy_items(&items, true, cx);
    }

    fn copy_single_item(&mut self, item: &ItemSummary, cx: &mut Context<Self>) {
        let single = [item_to_universal(item)];
        self.copy_items(&single, false, cx);
    }

    fn copy_items(
        &mut self,
        items: &[UniversalCiteItem],
        clear_cluster: bool,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let format = self.format;
        let pinned = self.state.read(cx).universal_picker_pinned;
        let res = self.state.update(cx, |st, cx| {
            st.format_and_copy_universal_citation(items, format, cx)
        });
        match res {
            Ok(output) => {
                self.last_copied = Some(output.plain.clone());
                self.copied_flash = Some(truncate_chars(&output.plain, 64));
                self.copied_flash_seq = self.copied_flash_seq.wrapping_add(1);
                let flash_seq = self.copied_flash_seq;
                if clear_cluster {
                    self.cluster.clear();
                }
                self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
                cx.notify();

                if pinned {
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(1600))
                            .await;
                        let _ = cx.update(|cx| {
                            let _ = this.update(cx, |view, cx| {
                                if view.copied_flash_seq == flash_seq {
                                    view.copied_flash = None;
                                    cx.notify();
                                }
                            });
                        });
                    })
                    .detach();
                } else {
                    let state_collapse = self.state.clone();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(320))
                            .await;
                        let _ = cx.update(|cx| {
                            if !state_collapse.read(cx).universal_picker_pinned {
                                state_collapse.update(cx, |st, cx| {
                                    st.set_edge_cite_sidebar_open(false, cx);
                                });
                            }
                            let _ = this.update(cx, |view, cx| {
                                if view.copied_flash_seq == flash_seq {
                                    view.copied_flash = None;
                                    cx.notify();
                                }
                            });
                        });
                    })
                    .detach();
                }
            }
            Err(err) => {
                self.state.update(cx, |st, cx| {
                    st.toast(
                        "Citation copy failed",
                        Some(err.to_string()),
                        zn_ui_state::ToastKind::Error,
                        cx,
                    );
                });
            }
        }
    }
}

impl Focusable for EdgeCiteSidebarView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for EdgeCiteSidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        zn_ui_theme::hot_call(|| {
            if self.needs_input_focus {
                self.needs_input_focus = false;
                let fh = self.input_focus_handle(cx);
                window.focus(&fh, cx);
            }

            let theme = cx.global::<ThemeTokens>().clone();
            let query = self.search_input.read(cx).text().to_owned();
            let (pinned, cite_style, latex_cmd) = {
                let st = self.state.read(cx);
                let items_rev = st.list_rows_revision();
                let items_len = st.items.len();
                if self.cached_items_rev != items_rev
                    || self.cached_items_len != items_len
                    || self.cached_query != query
                {
                    self.cached_matches = filter_library_items(&st.items, &query, false)
                        .into_iter()
                        .take(60)
                        .cloned()
                        .collect();
                    self.cached_query.clone_from(&query);
                    self.cached_items_rev = items_rev;
                    self.cached_items_len = items_len;
                }
                (
                    st.universal_picker_pinned,
                    st.cite_style.clone(),
                    st.universal_picker_latex_command.clone(),
                )
            };

            let surface_alpha = theme.floating_surface_alpha();
            let subtle_hover = with_alpha(theme.foreground, 0.08);
            let primary_hover = with_alpha(theme.primary, 0.08);
            let danger_hover = with_alpha(theme.destructive, 0.12);

            let pin_bg = if pinned {
                theme.primary_soft
            } else {
                theme.card_surface_bg()
            };
            let pin_border = if pinned {
                theme.primary_line
            } else {
                theme.border
            };
            let pin_fg = if pinned {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };
            let pin_icon_fg = if pinned {
                theme.primary_deep
            } else {
                theme.muted_foreground
            };

            let header = div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .w_full()
                .px(px(12.))
                .py(px(10.))
                .bg(theme.section_header_bg())
                .border_b_1()
                .border_color(theme.section_header_border())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .child(
                            div()
                                .id("edge-cite-collapse-btn")
                                .debug_selector(|| "edge-cite-collapse-btn".into())
                                .flex()
                                .size(px(26.))
                                .items_center()
                                .justify_center()
                                .rounded(px(theme.radius_md))
                                .cursor_pointer()
                                .hover(move |s| s.bg(subtle_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |st, cx| {
                                        st.set_edge_cite_sidebar_open(false, cx);
                                    });
                                }))
                                .child(icon("chevron-right", 14., theme.muted_foreground)),
                        )
                        .child(icon("quote", 14., theme.primary_deep))
                        .child(
                            div()
                                .font_family(theme.font_title.clone())
                                .text_size(px(14.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .whitespace_nowrap()
                                .child("Cite"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("edge-cite-refresh-clipboard-btn")
                                .debug_selector(|| "edge-cite-refresh-clipboard-btn".into())
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .h(px(26.))
                                .px(px(8.))
                                .rounded(px(theme.radius_md))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.card_surface_bg())
                                .cursor_pointer()
                                .hover(move |s| s.bg(primary_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |st, cx| {
                                        st.refresh_clipboard_citations_async(None, cx);
                                    });
                                    cx.notify();
                                }))
                                .child(icon("refresh-cw", 12.5, theme.muted_foreground))
                                .child(
                                    div()
                                        .text_size(px(11.5 * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .whitespace_nowrap()
                                        .child("Refresh"),
                                ),
                        )
                        .child(
                            div()
                                .id("edge-cite-pin-btn")
                                .debug_selector(|| "edge-cite-pin-btn".into())
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .h(px(26.))
                                .px(px(8.))
                                .rounded(px(theme.radius_md))
                                .border_1()
                                .border_color(pin_border)
                                .bg(pin_bg)
                                .cursor_pointer()
                                .when(!pinned, |d| d.hover(move |s| s.bg(primary_hover)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |st, cx| {
                                        let next = !st.universal_picker_pinned;
                                        st.set_universal_picker_pinned(next, cx);
                                    });
                                    cx.notify();
                                }))
                                .child(icon("pin", 13., pin_icon_fg))
                                .child(
                                    div()
                                        .text_size(px(11.5 * theme.scale))
                                        .font_weight(if pinned {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(pin_fg)
                                        .whitespace_nowrap()
                                        .child(if pinned { "Pinned" } else { "Pin" }),
                                ),
                        )
                        .child(
                            div()
                                .id("edge-cite-disable-btn")
                                .debug_selector(|| "edge-cite-disable-btn".into())
                                .flex()
                                .size(px(26.))
                                .items_center()
                                .justify_center()
                                .rounded(px(theme.radius_md))
                                .cursor_pointer()
                                .hover(move |s| s.bg(danger_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |st, cx| {
                                        st.set_universal_picker_edge_tab_enabled(false, cx);
                                    });
                                }))
                                .child(icon("x", 13., theme.muted_foreground)),
                        ),
                );

            // Format pills bar
            let active_fmt = self.format;
            let mut pills = div()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(3.))
                .w_full()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.muted)
                .p(px(3.));

            for (idx, fmt) in UniversalCiteFormat::ALL.iter().copied().enumerate() {
                let is_sel = fmt == active_fmt;
                pills = pills.child(
                    div()
                        .id(("edge-cite-format-pill", idx))
                        .debug_selector(move || format!("edge-cite-format-pill-{idx}"))
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .h(px(24.))
                        .px(px(6.))
                        .rounded(px(theme.radius_sm))
                        .cursor_pointer()
                        .when(is_sel, |d| {
                            d.bg(theme.primary_soft)
                                .border_1()
                                .border_color(theme.primary_line)
                        })
                        .when(!is_sel, |d| d.hover(move |s| s.bg(primary_hover)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_format(fmt, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(if is_sel {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if is_sel {
                                    theme.primary_deep
                                } else {
                                    theme.secondary_foreground
                                })
                                .whitespace_nowrap()
                                .child(fmt.label()),
                        ),
                );
            }

            let search_bar = div()
                .id("edge-cite-search")
                .debug_selector(|| "edge-cite-search".into())
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .w_full()
                .child(icon("search", 14., theme.muted_foreground))
                .child(div().flex_1().min_w_0().child(self.search_input.clone()));

            let mut body = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .p(px(10.))
                .gap(px(8.))
                .child(pills)
                .child(search_bar);

            if let Some(ref copied_preview) = self.copied_flash {
                body = body.child(
                    div()
                        .id("edge-cite-copied-banner")
                        .debug_selector(|| "edge-cite-copied-banner".into())
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .w_full()
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(theme.primary_line)
                        .bg(theme.primary_soft)
                        .px(px(10.))
                        .py(px(6.))
                        .child(icon("check", 13., theme.primary_deep))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_deep)
                                .child(SharedString::from(format!("Copied! — {copied_preview}"))),
                        ),
                );
            }

            // Cluster chips + live preview + Copy button
            if !self.cluster.is_empty() {
                let chip_close_hover = with_alpha(theme.foreground, 0.08);
                let mut chips = div().flex().flex_wrap().gap(px(4.)).w_full();
                for (idx, item) in self.cluster.iter().enumerate() {
                    chips = chips.child(
                        div()
                            .id(("edge-cite-chip", idx))
                            .debug_selector(move || format!("edge-cite-chip-{idx}"))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .h(px(24.))
                            .pl(px(7.))
                            .pr(px(3.))
                            .rounded(px(theme.radius_sm))
                            .border_1()
                            .border_color(theme.primary_line)
                            .bg(theme.primary_soft)
                            .child(
                                div()
                                    .max_w(px(180.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.primary_deep)
                                    .child(SharedString::from(item.chip_label())),
                            )
                            .child(
                                div()
                                    .id(("edge-cite-chip-remove", idx))
                                    .debug_selector(move || format!("edge-cite-chip-remove-{idx}"))
                                    .flex()
                                    .size(px(16.))
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(theme.radius_sm))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(chip_close_hover))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.remove_cluster_item(idx, cx);
                                    }))
                                    .child(icon("x", 10., theme.primary_deep)),
                            ),
                    );
                }

                let preview = self.live_preview(&cite_style, &latex_cmd);
                let count = self.cluster.len();
                let count_label = if count == 1 {
                    "1 item in cluster".to_owned()
                } else {
                    format!("{count} items in cluster")
                };

                let mut cluster_card = div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w_full()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.section_header_bg())
                    .p(px(8.))
                    .child(chips);

                if let Some(preview_line) = preview {
                    cluster_card = cluster_card.child(
                        div()
                            .debug_selector(|| "edge-cite-live-preview".into())
                            .w_full()
                            .rounded(px(theme.radius_sm))
                            .border_1()
                            .border_color(theme.border_soft)
                            .bg(theme.card_surface_bg())
                            .px(px(8.))
                            .py(px(5.))
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.secondary_foreground)
                                    .child(SharedString::from(preview_line)),
                            ),
                    );
                }

                cluster_card = cluster_card.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(SharedString::from(count_label)),
                        ),
                );

                body = body.child(cluster_card);
            }

            // Scrollable item list
            let mut list = div()
                .id("edge-cite-results")
                .occlude()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap(px(4.))
                .overflow_y_scroll()
                .pr(px(2.));

            if self.cached_matches.is_empty() {
                list = list.child(
                    div()
                        .px(px(10.))
                        .py(px(18.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(if query.trim().is_empty() {
                            "No items in the current library view."
                        } else {
                            "No matching items found."
                        }),
                );
            } else {
                let quick_hover_bg = theme.primary_soft;
                let quick_hover_border = theme.primary_line;
                for (idx, item) in self.cached_matches.iter().enumerate() {
                    let already_added = self
                        .cluster
                        .iter()
                        .any(|c| c.key.as_deref() == Some(item.key.as_str()));
                    let mut meta_parts = Vec::new();
                    if !item.creators_summary.trim().is_empty() {
                        meta_parts.push(item.creators_summary.trim().to_owned());
                    }
                    if let Some(y) = item.year {
                        meta_parts.push(y.to_string());
                    }
                    if let Some(ck) = item_citation_key(item) {
                        meta_parts.push(format!("@{ck}"));
                    }
                    let meta_line = meta_parts.join(" · ");
                    let venue = item
                        .publication
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("")
                        .to_owned();
                    let row_title = if item.title.trim().is_empty() {
                        "(Untitled)".to_owned()
                    } else {
                        item.title.clone()
                    };
                    let item_for_add = item.clone();
                    let item_for_copy = item.clone();
                    let row_bg = if already_added {
                        theme.primary_soft
                    } else {
                        theme.card_surface_bg()
                    };
                    let row_border = if already_added {
                        theme.primary_line
                    } else {
                        theme.card_surface_border(false)
                    };

                    list = list.child(
                        div()
                            .id(("edge-cite-item", idx))
                            .debug_selector(move || format!("edge-cite-item-{idx}"))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(8.))
                            .py(px(7.))
                            .rounded(px(theme.radius_md))
                            .border_1()
                            .border_color(row_border)
                            .bg(row_bg)
                            .cursor_pointer()
                            .hover(move |s| s.bg(primary_hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.add_library_item(&item_for_add, cx);
                            }))
                            .child(icon(
                                item_type_icon(&item.item_type),
                                14.,
                                if already_added {
                                    theme.primary_deep
                                } else {
                                    theme.muted_foreground
                                },
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .font_family(theme.font_title.clone())
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(12.5 * theme.scale))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child(SharedString::from(row_title)),
                                    )
                                    .when(!meta_line.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(11. * theme.scale))
                                                .text_color(theme.muted_foreground)
                                                .child(SharedString::from(meta_line)),
                                        )
                                    })
                                    .when(!venue.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(11. * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.journal)
                                                .child(SharedString::from(venue)),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .id(("edge-cite-quick-copy", idx))
                                    .debug_selector(move || format!("edge-cite-quick-copy-{idx}"))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .h(px(24.))
                                    .px(px(7.))
                                    .rounded(px(theme.radius_sm))
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.background)
                                    .cursor_pointer()
                                    .hover(move |s| {
                                        s.bg(quick_hover_bg).border_color(quick_hover_border)
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.copy_single_item(&item_for_copy, cx);
                                    }))
                                    .child(icon("copy", 12., theme.primary_deep))
                                    .child(
                                        div()
                                            .text_size(px(11. * theme.scale))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.primary_deep)
                                            .whitespace_nowrap()
                                            .child("Copy"),
                                    ),
                            ),
                    );
                }
            }

            body = body.child(list);

            let has_copy_target = !self.cluster.is_empty() || !self.cached_matches.is_empty();
            let footer_hint = if !self.cluster.is_empty() {
                format!("{} selected · Ctrl+Enter", self.cluster.len())
            } else if let Some(top) = self.cached_matches.first() {
                format!("Top match: {}", truncate_chars(&top.title, 24))
            } else {
                "Type to search library".to_owned()
            };
            let footer = div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .bg(theme.section_header_bg())
                .border_t_1()
                .border_color(theme.section_header_border())
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(footer_hint)),
                )
                .child(
                    button(
                        "edge-cite-copy-btn",
                        self.format.copy_button_label(),
                        Some("copy"),
                        if has_copy_target {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Outline
                        },
                        28.,
                        &theme,
                    )
                    .debug_selector(|| "edge-cite-copy-btn".into())
                    .when(!has_copy_target, |d| d.opacity(0.55))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.copy_cluster_or_top_match(cx);
                    })),
                );

            div()
                .id("edge-cite-sidebar-root")
                .debug_selector(|| "edge-cite-sidebar-root".into())
                .track_focus(&self.focus_handle)
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .border_l_1()
                .border_color(theme.border)
                .bg(with_alpha(theme.popover, surface_alpha))
                .text_color(theme.popover_foreground)
                .font_family(theme.font_sans.clone())
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                    if ev.keystroke.key == "escape" {
                        this.handle_escape(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if ev.keystroke.modifiers.alt
                        && !ev.keystroke.modifiers.control
                        && !ev.keystroke.modifiers.platform
                    {
                        let idx = match ev.keystroke.key.as_str() {
                            "1" => Some(0),
                            "2" => Some(1),
                            "3" => Some(2),
                            "4" => Some(3),
                            "5" => Some(4),
                            _ => None,
                        };
                        if let Some(fmt) = idx.and_then(UniversalCiteFormat::from_index) {
                            this.set_format(fmt, cx);
                            cx.stop_propagation();
                            return;
                        }
                    }
                    if ev.keystroke.key == "tab"
                        && !ev.keystroke.modifiers.control
                        && !ev.keystroke.modifiers.platform
                        && !ev.keystroke.modifiers.alt
                    {
                        let next = if ev.keystroke.modifiers.shift {
                            this.format.prev()
                        } else {
                            this.format.next()
                        };
                        this.set_format(next, cx);
                        cx.stop_propagation();
                        return;
                    }
                    if ev.keystroke.key == "enter"
                        && (ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform)
                    {
                        if this.cluster.is_empty() {
                            let query = this.search_input.read(cx).text().to_owned();
                            let next_match = {
                                let st = this.state.read(cx);
                                filter_library_items(&st.items, &query, false)
                                    .first()
                                    .copied()
                                    .cloned()
                            };
                            if let Some(item) = next_match {
                                this.add_library_item(&item, cx);
                            }
                        }
                        if !this.cluster.is_empty() {
                            this.copy_cluster(cx);
                            cx.stop_propagation();
                        }
                    }
                }))
                .child(header)
                .child(body)
                .child(footer)
                .into_any_element()
        })
    }
}

fn item_to_universal(item: &ItemSummary) -> UniversalCiteItem {
    let citekey = item_citation_key(item).unwrap_or_else(|| item.key.clone());
    let author = if !item.creators_summary.trim().is_empty() {
        first_creator_short(&item.creators_summary)
    } else {
        String::new()
    };
    UniversalCiteItem {
        id: item.key.clone(),
        citekey,
        author,
        year: item.year.map(|y| y.to_string()).unwrap_or_default(),
        locator: None,
        label: None,
        prefix: None,
        suffix: None,
        suppress_author: false,
        author_only: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn edge_cite_constants_match_contract() {
        assert_eq!(EDGE_CITE_HANDLE_W, 22.0);
        assert_eq!(EDGE_CITE_HANDLE_H, 96.0);
        assert_eq!(EDGE_CITE_SIDEBAR_W, 380.0);
    }

    #[test]
    fn item_to_universal_uses_citekey_and_author_short() {
        let mut fields = serde_json::Map::new();
        fields.insert("citationKey".into(), Value::String("vaswani2017".into()));
        let item = ItemSummary {
            key: "K1".into(),
            item_type: "journalArticle".into(),
            title: "Attention Is All You Need".into(),
            creators_summary: "Vaswani, Shazeer".into(),
            year: Some(2017),
            publication: Some("NeurIPS".into()),
            date_added: "2025-01-01".into(),
            primary_attachment: None,
            attachment_count: 0,
            note_count: 0,
            fields: Some(fields),
            creators: None,
            tags: None,
        };
        let u = item_to_universal(&item);
        assert_eq!(u.id, "K1");
        assert_eq!(u.citekey, "vaswani2017");
        assert_eq!(u.author, "Vaswani et al.");
        assert_eq!(u.year, "2017");
    }
}
