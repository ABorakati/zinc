//! Minimalist, Quiet Paper / ChatGPT-inspired New Tab start page.
//!
//! Lets users search or pick a PDF/document to open in the PDF Reader, or open/create a note
//! in the Full-Screen Note Editor (replacing the New Tab slot in place).

use gpui::{
    App, AppContext, Context, Div, Entity, FocusHandle, Focusable, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use zn_ui_state::{AppState, MenuAction, NewTabNoteEntry, NewTabPdfEntry};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, button, hot_call, icon,
    is_web_snapshot_content_type, with_alpha,
};

const RECENT_LIMIT: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterMode {
    All,
    Pdfs,
    Notes,
}

impl FilterMode {
    const ALL: [Self; 3] = [Self::All, Self::Pdfs, Self::Notes];

    const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Pdfs => "PDFs & Docs",
            Self::Notes => "Notes",
        }
    }

    const fn id(self) -> &'static str {
        match self {
            Self::All => "new-tab-filter-all",
            Self::Pdfs => "new-tab-filter-pdfs",
            Self::Notes => "new-tab-filter-notes",
        }
    }
}

enum TopMatch {
    Pdf(NewTabPdfEntry),
    Note(NewTabNoteEntry),
}

/// Start page rendered for `ActiveTab::NewTab(tab_id)`.
pub struct NewTabView {
    tab_id: String,
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    search_input: Entity<ZnTextInput>,
    filter_mode: FilterMode,
}

impl NewTabView {
    pub fn new(
        tab_id: String,
        state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let search_input = cx.new(|cx| {
            ZnTextInput::new(
                "Search PDFs and notes, or type a title for a new note...",
                cx,
            )
            .with_transparent_bg()
            .with_font_size(13.5)
        });

        cx.observe(&state, |_, _, cx| cx.notify()).detach();

        cx.subscribe(
            &search_input,
            |this, _input, event: &TextInputEvent, cx| {
                hot_call(|| match event {
                    TextInputEvent::Changed(_) => cx.notify(),
                    TextInputEvent::Submit(_) => this.submit_query(cx),
                    TextInputEvent::Cancel => {
                        let has_text = !this.search_input.read(cx).text().is_empty();
                        if has_text {
                            this.search_input.update(cx, |inp, cx| inp.set_text("", cx));
                            cx.notify();
                        }
                    }
                })
            },
        )
        .detach();

        let search_focus = {
            let app: &App = cx;
            search_input.read(app).focus_handle(app)
        };
        window.focus(&search_focus, cx);

        Self {
            tab_id,
            state,
            focus_handle,
            search_input,
            filter_mode: FilterMode::All,
        }
    }

    pub fn tab_id(&self) -> &str {
        &self.tab_id
    }

    pub fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        let fh = {
            let app: &App = cx;
            self.search_input.read(app).focus_handle(app)
        };
        window.focus(&fh, cx);
    }

    fn current_query(&self, cx: &Context<Self>) -> String {
        self.search_input.read(cx).text().trim().to_owned()
    }

    fn top_match_for(
        &self,
        pdfs: &[NewTabPdfEntry],
        notes: &[NewTabNoteEntry],
    ) -> Option<TopMatch> {
        match self.filter_mode {
            FilterMode::All => pdfs
                .first()
                .cloned()
                .map(TopMatch::Pdf)
                .or_else(|| notes.first().cloned().map(TopMatch::Note)),
            FilterMode::Pdfs => pdfs.first().cloned().map(TopMatch::Pdf),
            FilterMode::Notes => notes.first().cloned().map(TopMatch::Note),
        }
    }

    fn submit_query(&mut self, cx: &mut Context<Self>) {
        let query = self.current_query(cx);
        let (pdfs, notes) = self
            .state
            .read(cx)
            .list_recent_pdfs_and_notes(&query, RECENT_LIMIT);
        if let Some(top) = self.top_match_for(&pdfs, &notes) {
            match top {
                TopMatch::Pdf(entry) => self.open_pdf(entry, cx),
                TopMatch::Note(entry) => self.open_note(entry, cx),
            }
        } else if !query.is_empty() {
            self.create_note(Some(query), cx);
        }
    }

    fn trigger_primary_action(&mut self, cx: &mut Context<Self>) {
        let query = self.current_query(cx);
        let (pdfs, notes) = self
            .state
            .read(cx)
            .list_recent_pdfs_and_notes(&query, RECENT_LIMIT);
        if let Some(top) = self.top_match_for(&pdfs, &notes) {
            match top {
                TopMatch::Pdf(entry) => self.open_pdf(entry, cx),
                TopMatch::Note(entry) => self.open_note(entry, cx),
            }
        } else {
            let title = (!query.is_empty()).then_some(query);
            self.create_note(title, cx);
        }
    }

    fn open_pdf(&mut self, entry: NewTabPdfEntry, cx: &mut Context<Self>) {
        let tab_id = self.tab_id.clone();
        self.state.update(cx, |st, cx| {
            st.open_attachment_replacing_new_tab(
                &entry.att_key,
                &entry.title,
                &entry.item_key,
                &tab_id,
                cx,
            );
        });
    }

    fn open_note(&mut self, entry: NewTabNoteEntry, cx: &mut Context<Self>) {
        let tab_id = self.tab_id.clone();
        self.state.update(cx, |st, cx| {
            st.open_note_tab(
                &entry.note_key,
                &entry.title,
                entry.parent_key.clone(),
                Some(&tab_id),
                cx,
            );
        });
    }

    fn create_note(&mut self, initial_title: Option<String>, cx: &mut Context<Self>) {
        let tab_id = self.tab_id.clone();
        self.state.update(cx, |st, cx| {
            st.create_and_open_note_tab(initial_title.as_deref(), Some(&tab_id), cx);
        });
    }

    fn open_import_dialog(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| {
            st.run_menu_action(MenuAction::OpenImportDialog, cx);
        });
    }

    fn return_to_library(&mut self, cx: &mut Context<Self>) {
        let tab_id = self.tab_id.clone();
        self.state.update(cx, |st, cx| {
            st.close_new_tab(&tab_id, cx);
        });
    }

    fn toggle_filter(&mut self, mode: FilterMode, cx: &mut Context<Self>) {
        self.filter_mode = if self.filter_mode == mode {
            FilterMode::All
        } else {
            mode
        };
        cx.notify();
    }

    fn set_filter(&mut self, mode: FilterMode, cx: &mut Context<Self>) {
        if self.filter_mode != mode {
            self.filter_mode = mode;
            cx.notify();
        }
    }

    fn render_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.global::<ThemeTokens>().clone();
        let query = self.current_query(cx);
        let search_focused = {
            let app: &App = cx;
            self.search_input.read(app).focus_handle(app).is_focused(window)
        };
        let (pdfs, notes) = self
            .state
            .read(cx)
            .list_recent_pdfs_and_notes(&query, RECENT_LIMIT);
        let has_top_match = self.top_match_for(&pdfs, &notes).is_some();

        let root_id = SharedString::from(format!("new-tab-page-{}", self.tab_id));

        div()
            .id(root_id)
            .debug_selector(|| "new-tab-page".into())
            .track_focus(&self.focus_handle)
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .bg(theme.canvas)
            .font_family(theme.font_sans.clone())
            .child(
                div()
                    .w_full()
                    .max_w(px(740.))
                    .mx_auto()
                    .px(px(24.))
                    .py(px(44.))
                    .flex()
                    .flex_col()
                    .gap(px(24.))
                    .child(self.render_hero(&theme))
                    .child(self.render_search_bar(
                        &query,
                        search_focused,
                        has_top_match,
                        &theme,
                        cx,
                    ))
                    .child(self.render_mode_cards(pdfs.len(), notes.len(), &query, &theme, cx))
                    .child(self.render_results_section(&query, &pdfs, &notes, &theme, cx)),
            )
    }

    fn render_hero(&self, theme: &ThemeTokens) -> Div {
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .pt(px(8.))
            .child(
                div()
                    .text_size(px(24. * theme.scale))
                    .line_height(px(30. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child("What would you like to work on?"),
            )
            .child(
                div()
                    .text_size(px(13.5 * theme.scale))
                    .line_height(px(20. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("Open a PDF or document to read, or start a full-screen note."),
            )
    }

    fn render_search_bar(
        &self,
        query: &str,
        focused: bool,
        has_top_match: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let border_col = if focused {
            theme.primary
        } else {
            theme.border
        };
        let clear_hover = with_alpha(theme.foreground, 0.06);
        let (submit_label, submit_icon) = if has_top_match {
            ("Open", "arrow-right")
        } else {
            ("New Note", "plus")
        };

        div()
            .w_full()
            .rounded(px(14.))
            .border_1()
            .border_color(border_col)
            .bg(theme.background)
            .shadow(theme.sm_shadow())
            .px(px(14.))
            .py(px(8.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .child(icon("search", 16., theme.muted_foreground))
            .child(div().flex_1().min_w_0().child(self.search_input.clone()))
            .when(!query.is_empty(), |d| {
                d.child(
                    div()
                        .id("new-tab-search-clear")
                        .flex()
                        .flex_none()
                        .size(px(24.))
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(clear_hover))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.search_input.update(cx, |inp, cx| inp.set_text("", cx));
                            this.focus_search(window, cx);
                            cx.notify();
                        }))
                        .child(icon("x", 14., theme.muted_foreground)),
                )
            })
            .child(
                button(
                    "new-tab-search-submit",
                    submit_label,
                    Some(submit_icon),
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "new-tab-search-submit".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.trigger_primary_action(cx);
                })),
            )
    }

    fn render_mode_cards(
        &self,
        pdf_count: usize,
        note_count: usize,
        query: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let pdf_active = self.filter_mode == FilterMode::Pdfs;
        let note_active = self.filter_mode == FilterMode::Notes;
        let hover_bg = with_alpha(theme.foreground, 0.025);
        let hover_border = theme.primary_line;
        let query_title = (!query.is_empty()).then(|| query.to_owned());

        let pdf_border = if pdf_active {
            theme.primary
        } else {
            theme.border
        };
        let pdf_bg = if pdf_active {
            theme.primary_soft
        } else {
            theme.background
        };
        let pdf_hover_bg = if pdf_active {
            theme.primary_soft
        } else {
            hover_bg
        };

        let pdf_card = div()
            .id("new-tab-card-pdf")
            .debug_selector(|| "new-tab-card-pdf".into())
            .flex_1()
            .min_w(px(260.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .rounded(px(12.))
            .border_1()
            .border_color(pdf_border)
            .bg(pdf_bg)
            .p(px(16.))
            .cursor_pointer()
            .hover(move |s| s.bg(pdf_hover_bg).border_color(hover_border))
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_filter(FilterMode::Pdfs, cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(12.))
                    .child(mode_icon_pill("file-text", pdf_active, theme))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(14. * theme.scale))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child("PDF Reader"),
                                    )
                                    .child(count_pill(
                                        format_count(pdf_count, "document", "documents"),
                                        pdf_active,
                                        theme,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .line_height(px(18. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("Read and annotate PDFs, EPUBs, and saved web pages."),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        button(
                            "new-tab-browse-pdfs",
                            "Browse PDFs",
                            None,
                            if pdf_active {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Outline
                            },
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_filter(FilterMode::Pdfs, cx);
                        })),
                    )
                    .child(
                        button(
                            "new-tab-open-pdf-file",
                            "Open PDF file…",
                            Some("upload"),
                            ButtonVariant::Ghost,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_import_dialog(cx);
                        })),
                    ),
            );

        let note_border = if note_active {
            theme.primary
        } else {
            theme.border
        };
        let note_bg = if note_active {
            theme.primary_soft
        } else {
            theme.background
        };
        let note_hover_bg = if note_active {
            theme.primary_soft
        } else {
            hover_bg
        };

        let note_card = div()
            .id("new-tab-card-note")
            .debug_selector(|| "new-tab-card-note".into())
            .flex_1()
            .min_w(px(260.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .rounded(px(12.))
            .border_1()
            .border_color(note_border)
            .bg(note_bg)
            .p(px(16.))
            .cursor_pointer()
            .hover(move |s| s.bg(note_hover_bg).border_color(hover_border))
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_filter(FilterMode::Notes, cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(12.))
                    .child(mode_icon_pill("file-pen", note_active, theme))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(14. * theme.scale))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child("Note Editor"),
                                    )
                                    .child(count_pill(
                                        format_count(note_count, "note", "notes"),
                                        note_active,
                                        theme,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .line_height(px(18. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("Write or read notes distraction-free in full screen."),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        button(
                            "new-tab-create-note",
                            "New Note",
                            Some("plus"),
                            ButtonVariant::Primary,
                            28.,
                            theme,
                        )
                        .debug_selector(|| "new-tab-create-note".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.create_note(query_title.clone(), cx);
                        })),
                    )
                    .child(
                        button(
                            "new-tab-browse-notes",
                            "Browse Notes",
                            None,
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_filter(FilterMode::Notes, cx);
                        })),
                    ),
            );

        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(12.))
            .w_full()
            .child(pdf_card)
            .child(note_card)
    }

    fn render_results_section(
        &self,
        query: &str,
        pdfs: &[NewTabPdfEntry],
        notes: &[NewTabNoteEntry],
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut section = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(self.render_filter_header(query, pdfs.len(), notes.len(), theme, cx));

        let show_pdfs = matches!(self.filter_mode, FilterMode::All | FilterMode::Pdfs);
        let show_notes = matches!(self.filter_mode, FilterMode::All | FilterMode::Notes);
        let visible_pdfs: &[NewTabPdfEntry] = if show_pdfs { pdfs } else { &[] };
        let visible_notes: &[NewTabNoteEntry] = if show_notes { notes } else { &[] };

        if visible_pdfs.is_empty() && visible_notes.is_empty() {
            return section.child(self.render_empty_state(query, theme, cx));
        }

        let show_subheadings = self.filter_mode == FilterMode::All
            && !visible_pdfs.is_empty()
            && !visible_notes.is_empty();

        let mut list = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .w_full()
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .p(px(6.));

        if show_subheadings {
            list = list.child(list_group_label("Documents", theme));
        }
        for (idx, entry) in visible_pdfs.iter().enumerate() {
            list = list.child(self.render_pdf_row(idx, entry, theme, cx));
        }
        if show_subheadings {
            list = list.child(
                div()
                    .my(px(4.))
                    .mx(px(8.))
                    .h(px(1.))
                    .bg(theme.border_soft),
            );
            list = list.child(list_group_label("Notes", theme));
        }
        for (idx, entry) in visible_notes.iter().enumerate() {
            list = list.child(self.render_note_row(idx, entry, theme, cx));
        }

        section = section.child(list);
        section
    }

    fn render_filter_header(
        &self,
        query: &str,
        pdf_count: usize,
        note_count: usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut pills = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .rounded(px(9.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .p(px(2.));

        for mode in FilterMode::ALL {
            let active = self.filter_mode == mode;
            let count = match mode {
                FilterMode::All => pdf_count + note_count,
                FilterMode::Pdfs => pdf_count,
                FilterMode::Notes => note_count,
            };
            let hover_bg = with_alpha(theme.foreground, 0.05);
            pills = pills.child(
                div()
                    .id(mode.id())
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .rounded(px(7.))
                    .px(px(10.))
                    .py(px(4.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme.background).shadow(theme.sm_shadow()))
                    .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_filter(mode, cx);
                    }))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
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
                            .whitespace_nowrap()
                            .child(mode.label()),
                    )
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(count.to_string()),
                    ),
            );
        }

        let heading = if query.is_empty() {
            "Recent"
        } else {
            "Matches"
        };

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(heading),
            )
            .child(pills)
    }

    fn render_pdf_row(
        &self,
        idx: usize,
        entry: &NewTabPdfEntry,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (icon_name, kind_label) = doc_kind_meta(&entry.content_type, entry.file_path.as_deref());
        let subtitle = if entry.subtitle.trim().is_empty() {
            SharedString::from(kind_label)
        } else {
            SharedString::from(entry.subtitle.clone())
        };
        let title = SharedString::from(entry.title.clone());
        let row_entry = entry.clone();
        let hover_bg = with_alpha(theme.foreground, 0.045);

        div()
            .id(("new-tab-pdf-row", idx))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .w_full()
            .min_w_0()
            .rounded(px(8.))
            .px(px(12.))
            .py(px(9.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_pdf(row_entry.clone(), cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .size(px(28.))
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .bg(theme.muted)
                    .child(icon(icon_name, 14., theme.primary_deep)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(subtitle),
                    ),
            )
            .child(kind_pill(kind_label, theme.primary_soft, theme.primary_deep, theme))
    }

    fn render_note_row(
        &self,
        idx: usize,
        entry: &NewTabNoteEntry,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let subtitle_text = match (
            entry.parent_title.as_deref().filter(|s| !s.trim().is_empty()),
            entry.snippet.trim(),
        ) {
            (Some(parent), "") => format!("In {parent}"),
            (Some(parent), snippet) => format!("In {parent} · {snippet}"),
            (None, "") => {
                if entry.parent_key.is_none() {
                    "Standalone note".to_owned()
                } else {
                    "Empty note".to_owned()
                }
            }
            (None, snippet) => snippet.to_owned(),
        };
        let title = SharedString::from(entry.title.clone());
        let subtitle = SharedString::from(subtitle_text);
        let row_entry = entry.clone();
        let hover_bg = with_alpha(theme.foreground, 0.045);

        div()
            .id(("new-tab-note-row", idx))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .w_full()
            .min_w_0()
            .rounded(px(8.))
            .px(px(12.))
            .py(px(9.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_note(row_entry.clone(), cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .size(px(28.))
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .bg(theme.muted)
                    .child(icon("file-pen", 14., theme.foreground)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(subtitle),
                    ),
            )
            .child(kind_pill("Note", theme.muted, theme.secondary_foreground, theme))
    }

    fn render_empty_state(
        &self,
        query: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let (title, description): (SharedString, SharedString) = if !query.is_empty() {
            (
                SharedString::from(format!("No matches for \"{query}\"")),
                SharedString::from(
                    "Try a different search, or create a new full-screen note with this title.",
                ),
            )
        } else {
            match self.filter_mode {
                FilterMode::All => (
                    SharedString::from("Nothing here yet"),
                    SharedString::from(
                        "Add a PDF or document to your library, or start a new note right here.",
                    ),
                ),
                FilterMode::Pdfs => (
                    SharedString::from("No PDFs or documents yet"),
                    SharedString::from(
                        "Import a PDF, EPUB, or saved web page to read and annotate it.",
                    ),
                ),
                FilterMode::Notes => (
                    SharedString::from("No notes yet"),
                    SharedString::from(
                        "Start a fresh note in the distraction-free full-screen editor.",
                    ),
                ),
            }
        };

        let query_title = (!query.is_empty()).then(|| query.to_owned());
        let create_label = if !query.is_empty() {
            format!("Create note \"{query}\"")
        } else {
            "New Note".to_owned()
        };

        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .w_full()
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .px(px(24.))
            .py(px(36.))
            .child(
                div()
                    .flex()
                    .size(px(38.))
                    .items_center()
                    .justify_center()
                    .rounded(px(10.))
                    .bg(theme.muted)
                    .child(icon(
                        if self.filter_mode == FilterMode::Pdfs {
                            "file-text"
                        } else {
                            "file-pen"
                        },
                        18.,
                        theme.muted_foreground,
                    )),
            )
            .child(
                div()
                    .text_size(px(14. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .line_height(px(18. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(description),
            )
            .child(
                div()
                    .pt(px(6.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(
                        button(
                            "new-tab-empty-create-note",
                            create_label,
                            Some("plus"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.create_note(query_title.clone(), cx);
                        })),
                    )
                    .child(
                        button(
                            "new-tab-empty-library",
                            "Open Library",
                            Some("library"),
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.return_to_library(cx);
                        })),
                    ),
            )
    }
}

impl Focusable for NewTabView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NewTabView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

fn mode_icon_pill(icon_name: &str, active: bool, theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_none()
        .size(px(36.))
        .items_center()
        .justify_center()
        .rounded(px(9.))
        .border_1()
        .border_color(if active {
            theme.primary
        } else {
            theme.primary_line
        })
        .bg(if active {
            theme.primary_tint
        } else {
            theme.primary_soft
        })
        .child(icon(icon_name, 17., theme.primary_deep))
}

fn count_pill(label: String, active: bool, theme: &ThemeTokens) -> Div {
    let (bg, fg, border) = if active {
        (theme.primary_tint, theme.primary_deep, theme.primary_line)
    } else {
        (theme.muted, theme.muted_foreground, theme.border)
    };
    div()
        .flex_none()
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .px(px(7.))
        .py(px(1.))
        .text_size(px(10.5 * theme.scale))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .whitespace_nowrap()
        .child(label)
}

fn kind_pill(label: &'static str, bg: Hsla, fg: Hsla, theme: &ThemeTokens) -> Div {
    div()
        .flex_none()
        .rounded_full()
        .border_1()
        .border_color(theme.border_soft)
        .bg(bg)
        .px(px(8.))
        .py(px(2.))
        .text_size(px(10.5 * theme.scale))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .whitespace_nowrap()
        .child(label)
}

fn list_group_label(label: &'static str, theme: &ThemeTokens) -> Div {
    div()
        .px(px(12.))
        .pt(px(6.))
        .pb(px(2.))
        .text_size(px(10.5 * theme.scale))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted_foreground)
        .child(label)
}

fn format_count(n: usize, singular: &str, plural: &str) -> String {
    if n == 1 {
        format!("1 {singular}")
    } else {
        format!("{n} {plural}")
    }
}

fn doc_kind_meta(content_type: &str, file_path: Option<&str>) -> (&'static str, &'static str) {
    if is_web_snapshot_content_type(content_type) {
        return ("globe", "Web");
    }
    let ct_epub = content_type
        .as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"epub"));
    let path_epub = file_path.is_some_and(|p| {
        p.len() >= 5 && p.as_bytes()[p.len() - 5..].eq_ignore_ascii_case(b".epub")
    });
    if ct_epub || path_epub {
        ("book-open", "EPUB")
    } else {
        ("file-text", "PDF")
    }
}
