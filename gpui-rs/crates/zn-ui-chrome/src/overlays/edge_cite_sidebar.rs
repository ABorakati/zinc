//! Samsung Edge-Panel-style floating citation pull tab (`EdgeCiteHandleView`) and slide-out
//! right-edge citation sidebar (`EdgeCiteSidebarView`).
//!
//! Both views are pure GPUI + `ThemeTokens` and compile cleanly on desktop and `wasm32`.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use gpui::{
    Anchor, AnyElement, AnyView, App, AppContext, AsyncApp, Context, CursorStyle, Entity,
    FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, anchored, deferred, div,
    px,
};
use zn_ui_state::{
    AppState, CiteEngine, CitePreviewSample, ItemSummary, RepoStyleEntry, StyleCatalogEntry,
    ToastKind, UniversalCiteFormat, UniversalCiteItem, download_and_install_repo_style,
    fetch_or_load_repo_index, format_latex_cluster, format_pandoc_cluster,
    format_scannable_cluster, search_repo_styles, search_styles,
};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, button, icon, item_type_icon,
    scroll_thumb_overlay, toggle_switch, with_alpha,
};

use super::integration_dialog::{
    BUNDLED_STYLES, ClusterItem, alt_key_name, filter_library_items, first_creator_short,
    item_citation_key, normalize_style_id, truncate_chars,
};

/// Width (logical px) of the slim right-edge pull tab handle.
pub const EDGE_CITE_HANDLE_W: f32 = 22.0;
/// Height (logical px) of the slim right-edge pull tab handle.
pub const EDGE_CITE_HANDLE_H: f32 = 96.0;
/// Width (logical px) of the expanded right-edge floating citation sidebar.
pub const EDGE_CITE_SIDEBAR_W: f32 = 380.0;
/// Minimum width (logical px) when resizing the right-edge citation sidebar.
pub const EDGE_CITE_SIDEBAR_MIN_W: f32 = 320.0;
/// Maximum width (logical px) when resizing the right-edge citation sidebar.
pub const EDGE_CITE_SIDEBAR_MAX_W: f32 = 720.0;

struct SidebarDrag {
    grab_offset: f32,
    width: f32,
}

impl SidebarDrag {
    fn start(surface_w: f32, panel_w: f32, x: f32) -> Self {
        Self {
            grab_offset: x - (surface_w - panel_w),
            width: panel_w,
        }
    }

    fn width_at(&self, surface_w: f32, x: f32) -> f32 {
        // Both measurements are surface-local. Never add a delta to a pending width.
        (surface_w - x + self.grab_offset)
            .round()
            .clamp(EDGE_CITE_SIDEBAR_MIN_W, EDGE_CITE_SIDEBAR_MAX_W)
    }
}

fn next_sidebar_width(width: f32) -> f32 {
    if width < 430.0 {
        480.0
    } else if width < 560.0 {
        620.0
    } else {
        EDGE_CITE_SIDEBAR_W
    }
}

/// Slim always-on pull tab docked to the right edge of the screen.
///
/// Clicking the tab opens [`EdgeCiteSidebarView`] via `AppState::set_edge_cite_sidebar_open(true)`.
pub struct EdgeCiteHandleView {
    state: Entity<AppState>,
}

impl EdgeCiteHandleView {
    pub fn new(state: Entity<AppState>, _cx: &mut Context<Self>) -> Self {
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

/// Popular bundled styles surfaced in the standalone Citation Settings panel.
const POPULAR_CITE_STYLES: &[(&str, &str)] = &[
    ("apa", "APA 7th"),
    ("vancouver", "Vancouver"),
    ("chicago-author-date", "Chicago"),
    ("harvard-cite-them-right", "Harvard"),
    ("ieee", "IEEE"),
    ("nature", "Nature"),
    ("mla", "MLA 9th"),
];

struct CiteSettingsTooltip(SharedString);

impl Render for CiteSettingsTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .px(px(8.))
            .py(px(4.))
            .max_w(px(260.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.sm_shadow())
            .font_family(theme.font_sans.clone())
            .text_size(px(11.5 * theme.scale))
            .text_color(theme.popover_foreground)
            .child(self.0.clone())
    }
}

pub(super) fn cite_settings_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| cx.new(|_| CiteSettingsTooltip(text.clone())).into()
}

/// Short human-readable label for the active CSL style shown on the Citation Manager quick chip.
pub(super) fn short_style_label(raw_style: &str) -> String {
    let norm = normalize_style_id(raw_style);
    if norm.is_empty() {
        return "APA 7th".to_owned();
    }
    if let Some(&(_, label)) = POPULAR_CITE_STYLES
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(&norm))
    {
        return label.to_owned();
    }
    if let Some(&(_, title, _)) = BUNDLED_STYLES
        .iter()
        .find(|(id, _, _)| id.eq_ignore_ascii_case(&norm))
    {
        return truncate_chars(title, 18);
    }
    truncate_chars(&norm, 18)
}

/// Loading state of the lazily fetched Zotero Style Repository index (2,867+ styles).
#[derive(Debug, Clone)]
pub(super) enum StandaloneRepoState {
    Idle,
    Loading,
    Loaded(Vec<RepoStyleEntry>),
    Error(String),
}

/// Shared searchable citation style picker state embedded in both [`EdgeCiteSidebarView`] and
/// [`super::integration_dialog::IntegrationDialogView`].
pub(super) struct StandaloneStylePickerState {
    pub style_search_input: Entity<ZnTextInput>,
    pub style_list_scroll: ScrollHandle,
    cached_installed_query: Option<String>,
    cached_installed_matches: Vec<StyleCatalogEntry>,
    pub repo_state: StandaloneRepoState,
    pub browse_repo: bool,
    pub installing_style_id: Option<String>,
}

impl StandaloneStylePickerState {
    pub(super) fn new<V: 'static>(
        on_cancel: impl Fn(&mut V, &mut Context<V>) + 'static,
        cx: &mut Context<V>,
    ) -> Self {
        let style_search_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteSearchStyles), cx)
                .with_bordered()
                .with_font_size(12.)
        });
        cx.subscribe(
            &style_search_input,
            move |this: &mut V, _input, event: &TextInputEvent, cx| {
                zn_ui_theme::hot_call(|| match event {
                    TextInputEvent::Changed(_) | TextInputEvent::Submit(_) => cx.notify(),
                    TextInputEvent::Cancel => on_cancel(this, cx),
                });
            },
        )
        .detach();
        Self {
            style_search_input,
            style_list_scroll: ScrollHandle::new(),
            cached_installed_query: None,
            cached_installed_matches: Vec::new(),
            repo_state: StandaloneRepoState::Idle,
            browse_repo: false,
            installing_style_id: None,
        }
    }

    pub(super) fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.style_search_input.read(cx).focus_handle(cx)
    }

    pub(super) fn invalidate_installed(&mut self) {
        self.cached_installed_query = None;
    }

    fn refresh_installed_cache(&mut self, query: &str) {
        if self.cached_installed_query.as_deref() != Some(query) {
            self.cached_installed_matches = search_styles(query, None);
            self.cached_installed_query = Some(query.to_owned());
        }
    }

    /// Loads the Zotero Style Repository index in the background when a local cache is already
    /// present (zero network wait in offline/test environments), or on `wasm32`.
    pub(super) fn ensure_repo_loaded_if_cached<V: 'static>(
        &mut self,
        get_picker: fn(&mut V) -> &mut Self,
        cx: &mut Context<V>,
    ) {
        if !matches!(self.repo_state, StandaloneRepoState::Idle) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let should_autoload = zn_ui_state::styles_index_cache_path().is_file();
        #[cfg(target_arch = "wasm32")]
        let should_autoload = true;
        if should_autoload {
            self.load_repo_index(false, get_picker, cx);
        }
    }

    pub(super) fn load_repo_index<V: 'static>(
        &mut self,
        force_refresh: bool,
        get_picker: fn(&mut V) -> &mut Self,
        cx: &mut Context<V>,
    ) {
        if matches!(self.repo_state, StandaloneRepoState::Loading) {
            return;
        }
        self.repo_state = StandaloneRepoState::Loading;
        cx.notify();

        let bg = cx
            .background_executor()
            .spawn(async move { fetch_or_load_repo_index(force_refresh) });
        cx.spawn(async move |this: WeakEntity<V>, cx: &mut AsyncApp| {
            let result = bg.await;
            let _ = this.update(cx, |view, cx| {
                let picker = get_picker(view);
                picker.repo_state = match result {
                    Ok(entries) => StandaloneRepoState::Loaded(entries),
                    Err(err) => StandaloneRepoState::Error(err),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn install_and_select_repo_style<V: 'static>(
        &mut self,
        style_id: String,
        style_title: String,
        state: Entity<AppState>,
        get_picker: fn(&mut V) -> &mut Self,
        on_style_changed: fn(&mut V, &mut Context<V>),
        cx: &mut Context<V>,
    ) {
        if self.installing_style_id.is_some() {
            return;
        }
        self.installing_style_id = Some(style_id.clone());
        cx.notify();

        let id_for_bg = style_id.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { download_and_install_repo_style(&id_for_bg) });
        cx.spawn(async move |this: WeakEntity<V>, cx: &mut AsyncApp| {
            let result = bg.await;
            let _ = this.update(cx, |view, cx| {
                let picker = get_picker(view);
                picker.installing_style_id = None;
                match result {
                    Ok(installed) => {
                        if let StandaloneRepoState::Loaded(ref mut entries) = picker.repo_state {
                            for item in entries.iter_mut() {
                                if item.id.eq_ignore_ascii_case(&style_id)
                                    || item.id.eq_ignore_ascii_case(&installed.id)
                                {
                                    item.installed = true;
                                }
                            }
                        }
                        picker.invalidate_installed();
                        let chosen_id = installed.id.clone();
                        let chosen_title = installed.title.clone();
                        state.update(cx, |st, cx| {
                            st.cite_style = chosen_id;
                            st.refresh_cite_preview(cx);
                            st.save_prefs_now();
                            st.toast(
                                zn_ui_theme::tf(
                                    zn_i18n::MsgId::CiteToastInstalledStyle,
                                    &[("title", zn_i18n::Arg::Text(&chosen_title))],
                                ),
                                Some(zn_ui_theme::tr(zn_i18n::MsgId::CiteToastInstalledStyleDesc).to_string()),
                                ToastKind::Success,
                                cx,
                            );
                            cx.notify();
                        });
                        on_style_changed(view, cx);
                    }
                    Err(err) => {
                        state.update(cx, |st, cx| {
                            st.toast(
                                zn_ui_theme::tf(
                                    zn_i18n::MsgId::CiteToastInstallStyleErr,
                                    &[("title", zn_i18n::Arg::Text(&style_title))],
                                ),
                                Some(err),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Compact 1-line description shown inside the Citation Manager format dropdown.
fn format_dropdown_hint(fmt: UniversalCiteFormat) -> SharedString {
    match fmt {
        UniversalCiteFormat::PlainText => zn_ui_theme::tr(zn_i18n::MsgId::CiteFmtPlainDesc),
        UniversalCiteFormat::Formatted => zn_ui_theme::tr(zn_i18n::MsgId::CiteFmtFormattedDesc),
        UniversalCiteFormat::Bibliography => zn_ui_theme::tr(zn_i18n::MsgId::CiteFmtBibDesc),
        UniversalCiteFormat::Latex => SharedString::from("\\cite{key}"),
        UniversalCiteFormat::Pandoc => SharedString::from("[@key]"),
        UniversalCiteFormat::Scannable => SharedString::from("{Author, Year}"),
    }
}

/// Shared searchable citation style picker section (installed + 2,800+ Zotero Style Repository)
/// rendered both inside [`render_standalone_cite_settings`] and inside the inline quick Style
/// Dropdown of [`EdgeCiteSidebarView`].
#[allow(
    clippy::too_many_arguments,
    reason = "shared GPUI render helper threads view state, callbacks, and theme tokens"
)]
fn render_style_picker_panel<V: 'static>(
    id_prefix: &'static str,
    state: &Entity<AppState>,
    style_picker: &mut StandaloneStylePickerState,
    active_style: &str,
    compact_dropdown: bool,
    get_picker: fn(&mut V) -> &mut StandaloneStylePickerState,
    on_style_changed: fn(&mut V, &mut Context<V>),
    theme: &ThemeTokens,
    cx: &mut Context<V>,
) -> gpui::Div {
    let primary_hover = with_alpha(theme.primary, 0.08);
    let style_query = style_picker.style_search_input.read(cx).text().to_owned();
    let query_trimmed = style_query.trim();
    style_picker.refresh_installed_cache(query_trimmed);

    let browse_repo = style_picker.browse_repo;
    let browse_btn_id: SharedString = format!("{id_prefix}-browse-repo-btn").into();
    let browse_btn_label: SharedString = match &style_picker.repo_state {
        StandaloneRepoState::Loading => zn_ui_theme::tr(zn_i18n::MsgId::CiteRepoLoading),
        StandaloneRepoState::Loaded(entries) => {
            if browse_repo {
                zn_ui_theme::tr(zn_i18n::MsgId::CiteRepoHide)
            } else {
                zn_ui_theme::tf(
                    zn_i18n::MsgId::CiteRepoBrowseCount,
                    &[("count", zn_i18n::Arg::Int(entries.len() as i64))],
                )
            }
        }
        StandaloneRepoState::Idle | StandaloneRepoState::Error(_) => {
            if browse_repo {
                zn_ui_theme::tr(zn_i18n::MsgId::CiteRepoHide)
            } else {
                zn_ui_theme::tr(zn_i18n::MsgId::CiteRepoBrowse)
            }
        }
    };

    let style_header = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .w_full()
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteStyleTitle)),
        )
        .child(
            div()
                .id(browse_btn_id)
                .debug_selector(move || format!("{id_prefix}-browse-repo-btn"))
                .flex()
                .items_center()
                .gap(px(4.))
                .h(px(crate::grow(theme.scale, 22.)))
                .px(px(7.))
                .rounded(px(theme.radius_sm))
                .border_1()
                .cursor_pointer()
                .when(browse_repo, |d| {
                    d.bg(theme.primary_soft).border_color(theme.primary_line)
                })
                .when(!browse_repo, |d| {
                    d.bg(theme.card_surface_bg())
                        .border_color(theme.border)
                        .hover(move |s| s.bg(primary_hover))
                })
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    let picker = get_picker(this);
                    picker.browse_repo = !picker.browse_repo;
                    if picker.browse_repo
                        && matches!(
                            picker.repo_state,
                            StandaloneRepoState::Idle | StandaloneRepoState::Error(_)
                        )
                    {
                        picker.load_repo_index(false, get_picker, cx);
                    }
                    cx.notify();
                }))
                .child(icon(
                    "globe",
                    11.,
                    if browse_repo {
                        theme.primary_deep
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if browse_repo {
                            theme.primary_deep
                        } else {
                            theme.secondary_foreground
                        })
                        .whitespace_nowrap()
                        .child(browse_btn_label),
                ),
        );

    let style_search_id: SharedString = format!("{id_prefix}-style-search").into();
    let style_search_row = div()
        .id(style_search_id)
        .debug_selector(move || format!("{id_prefix}-style-search"))
        .flex()
        .items_center()
        .gap(px(6.))
        .w_full()
        .child(icon("search", 13., theme.muted_foreground))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(style_picker.style_search_input.clone()),
        );

    let mut style_section = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .w_full()
        .child(style_header)
        .child(style_search_row);

    // Quick-pick pills for popular styles when search query is empty (preserves existing pill IDs).
    if query_trimmed.is_empty() {
        let mut style_items: Vec<(String, String)> =
            Vec::with_capacity(POPULAR_CITE_STYLES.len() + 1);
        if !active_style.is_empty()
            && !POPULAR_CITE_STYLES
                .iter()
                .any(|(id, _)| id.eq_ignore_ascii_case(active_style))
        {
            let label = BUNDLED_STYLES
                .iter()
                .find(|(id, _, _)| id.eq_ignore_ascii_case(active_style))
                .map(|(_, title, _)| truncate_chars(title, 26))
                .unwrap_or_else(|| active_style.to_owned());
            style_items.push((active_style.to_owned(), label));
        }
        for &(id, label) in POPULAR_CITE_STYLES {
            style_items.push((id.to_owned(), label.to_owned()));
        }

        let mut style_pills = div().flex().flex_wrap().gap(px(5.)).w_full();
        for (style_id, label) in style_items {
            let is_active = style_id.eq_ignore_ascii_case(active_style);
            let st_click = state.clone();
            let style_id_click = style_id.clone();
            let style_id_sel = style_id.clone();
            let pill_id: SharedString = format!("{id_prefix}-style-{style_id}").into();
            style_pills = style_pills.child(
                div()
                    .id(pill_id)
                    .debug_selector(move || format!("{id_prefix}-style-{style_id_sel}"))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(crate::grow(theme.scale, 26.)))
                    .px(px(9.))
                    .rounded(px(theme.radius_sm))
                    .border_1()
                    .cursor_pointer()
                    .when(is_active, |d| {
                        d.bg(theme.primary_soft).border_color(theme.primary_line)
                    })
                    .when(!is_active, |d| {
                        d.bg(theme.card_surface_bg())
                            .border_color(theme.border)
                            .hover(move |s| s.bg(primary_hover))
                    })
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        let target = style_id_click.clone();
                        st_click.update(cx, |st, cx| {
                            st.cite_style = target;
                            st.refresh_cite_preview(cx);
                            st.save_prefs_now();
                            cx.notify();
                        });
                        on_style_changed(this, cx);
                    }))
                    .when(is_active, |d| {
                        d.child(icon("check", 11., theme.primary_deep))
                    })
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_active {
                                theme.primary_deep
                            } else {
                                theme.secondary_foreground
                            })
                            .whitespace_nowrap()
                            .child(SharedString::from(label)),
                    ),
            );
        }
        style_section = style_section.child(style_pills);
    }

    // Compact scrollable list of matching installed styles + Zotero Style Repository matches.
    let list_max_h = if compact_dropdown {
        if query_trimmed.is_empty() && !browse_repo {
            px(150.)
        } else {
            px(210.)
        }
    } else if query_trimmed.is_empty() && !browse_repo {
        px(120.)
    } else {
        px(160.)
    };
    let style_list_id: SharedString = format!("{id_prefix}-style-list").into();
    let mut style_list = div()
        .id(style_list_id)
        .debug_selector(move || format!("{id_prefix}-style-list"))
        .occlude()
        .flex()
        .flex_col()
        .gap(px(2.))
        .w_full()
        .max_h(list_max_h)
        .overflow_y_scroll()
        .track_scroll(&style_picker.style_list_scroll)
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card_surface_bg())
        .p(px(4.))
        .pr(px(10.));

    let mut installed_ids: HashSet<String> = HashSet::new();
    let installed_count = style_picker.cached_installed_matches.len();
    for (idx, entry) in style_picker.cached_installed_matches.iter().enumerate() {
        installed_ids.insert(entry.id.to_ascii_lowercase());
        let is_active = entry.id.eq_ignore_ascii_case(active_style);
        let st_click = state.clone();
        let style_id_click = entry.id.clone();
        let style_id_sel = entry.id.clone();
        let row_id: SharedString = format!("{id_prefix}-installed-style-{idx}").into();
        let cat_label = zn_i18n::t(match entry.category.as_str() {
            "numeric" => zn_i18n::MsgId::IntStyleNumeric,
            "note" => zn_i18n::MsgId::ListChildNote,
            _ => zn_i18n::MsgId::IntStyleAuthorDate,
        });
        let meta = format!("{} · {}", entry.id, cat_label);
        style_list = style_list.child(
            div()
                .id(row_id)
                .debug_selector(move || format!("{id_prefix}-installed-style-{style_id_sel}"))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .px(px(7.))
                .py(px(5.))
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .when(is_active, |d| d.bg(theme.primary_soft))
                .hover(move |s| s.bg(primary_hover))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    let target = style_id_click.clone();
                    st_click.update(cx, |st, cx| {
                        st.cite_style = target;
                        st.refresh_cite_preview(cx);
                        st.save_prefs_now();
                        cx.notify();
                    });
                    on_style_changed(this, cx);
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(if is_active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if is_active {
                                    theme.primary_deep
                                } else {
                                    theme.foreground
                                })
                                .child(SharedString::from(entry.title.clone())),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(10. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(SharedString::from(meta)),
                        ),
                )
                .when(is_active, |d| {
                    d.child(icon("check", 12., theme.primary_deep))
                }),
        );
    }

    let show_repo_section = !query_trimmed.is_empty() || browse_repo;
    if show_repo_section {
        match &style_picker.repo_state {
            StandaloneRepoState::Idle => {
                let load_id: SharedString = format!("{id_prefix}-load-repo-btn").into();
                style_list = style_list.child(
                    div()
                        .id(load_id)
                        .debug_selector(move || format!("{id_prefix}-load-repo-btn"))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .mt(px(2.))
                        .px(px(7.))
                        .py(px(6.))
                        .rounded(px(theme.radius_sm))
                        .border_1()
                        .border_color(theme.border_soft)
                        .bg(theme.background)
                        .cursor_pointer()
                        .hover(move |s| s.bg(primary_hover))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            let picker = get_picker(this);
                            picker.browse_repo = true;
                            picker.load_repo_index(false, get_picker, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .min_w_0()
                                .child(icon("globe", 12., theme.primary_deep))
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(11. * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.primary_deep)
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteSearchRepo)),
                                ),
                        )
                        .child(icon("download", 11., theme.primary_deep)),
                );
            }
            StandaloneRepoState::Loading => {
                style_list = style_list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(7.))
                        .py(px(6.))
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(icon("loader", 12., theme.muted_foreground))
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteLoadingRepo)),
                );
            }
            StandaloneRepoState::Error(err_msg) => {
                let retry_id: SharedString = format!("{id_prefix}-repo-retry-btn").into();
                let err_short = truncate_chars(err_msg, 64);
                style_list = style_list.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .px(px(7.))
                        .py(px(6.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(10.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(zn_ui_theme::tf(
                                    zn_i18n::MsgId::CiteRepoOffline,
                                    &[("err", zn_i18n::Arg::Text(&err_short))],
                                )),
                        )
                        .child(
                            div()
                                .id(retry_id)
                                .debug_selector(move || format!("{id_prefix}-repo-retry-btn"))
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(theme.radius_sm))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.background)
                                .cursor_pointer()
                                .hover(move |s| s.bg(primary_hover))
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    get_picker(this).load_repo_index(true, get_picker, cx);
                                }))
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteRetry)),
                        ),
                );
            }
            StandaloneRepoState::Loaded(entries) => {
                let repo_hits: Vec<RepoStyleEntry> =
                    search_repo_styles(entries, query_trimmed, None, 20)
                        .into_iter()
                        .filter(|e| !installed_ids.contains(&e.id.to_ascii_lowercase()))
                        .collect();
                if !repo_hits.is_empty() {
                    style_list = style_list.child(
                        div()
                            .px(px(7.))
                            .pt(px(4.))
                            .pb(px(2.))
                            .text_size(px(10. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::CiteRepoHeading)),
                    );
                    for (idx, entry) in repo_hits.into_iter().enumerate() {
                        let is_installing =
                            style_picker.installing_style_id.as_deref() == Some(entry.id.as_str());
                        let is_installed = entry.installed;
                        let is_active = entry.id.eq_ignore_ascii_case(active_style);
                        let st_click = state.clone();
                        let style_id_click = entry.id.clone();
                        let style_title_click = entry.title.clone();
                        let style_id_sel = entry.id.clone();
                        let row_id: SharedString = format!("{id_prefix}-repo-style-{idx}").into();
                        let fmt_label = zn_i18n::t(match entry.format.as_str() {
                            "numeric" => zn_i18n::MsgId::IntStyleNumeric,
                            "note" => zn_i18n::MsgId::ListChildNote,
                            "author" => zn_i18n::MsgId::ItemPaneAuthor,
                            "label" => zn_i18n::MsgId::CiteStyleFormatLabel,
                            _ => zn_i18n::MsgId::IntStyleAuthorDate,
                        });
                        let meta = format!("{} · {}", entry.id, fmt_label);

                        style_list = style_list.child(
                            div()
                                .id(row_id)
                                .debug_selector(move || {
                                    format!("{id_prefix}-repo-style-{style_id_sel}")
                                })
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .px(px(7.))
                                .py(px(5.))
                                .rounded(px(theme.radius_sm))
                                .cursor_pointer()
                                .hover(move |s| s.bg(primary_hover))
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    if is_installed {
                                        let target = style_id_click.clone();
                                        st_click.update(cx, |st, cx| {
                                            st.cite_style = target;
                                            st.refresh_cite_preview(cx);
                                            st.save_prefs_now();
                                            cx.notify();
                                        });
                                        on_style_changed(this, cx);
                                    } else {
                                        get_picker(this).install_and_select_repo_style(
                                            style_id_click.clone(),
                                            style_title_click.clone(),
                                            st_click.clone(),
                                            get_picker,
                                            on_style_changed,
                                            cx,
                                        );
                                    }
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(11.5 * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.foreground)
                                                .child(SharedString::from(entry.title)),
                                        )
                                        .child(
                                            div()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(10. * theme.scale))
                                                .text_color(theme.muted_foreground)
                                                .child(SharedString::from(meta)),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap(px(3.))
                                        .px(px(6.))
                                        .py(px(2.))
                                        .rounded(px(theme.radius_sm))
                                        .border_1()
                                        .border_color(if is_active || is_installed {
                                            theme.primary_line
                                        } else {
                                            theme.border
                                        })
                                        .bg(if is_active || is_installed {
                                            theme.primary_soft
                                        } else {
                                            theme.background
                                        })
                                        .child(icon(
                                            if is_installing {
                                                "loader"
                                            } else if is_active || is_installed {
                                                "check"
                                            } else {
                                                "download"
                                            },
                                            10.5,
                                            theme.primary_deep,
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(10. * theme.scale))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.primary_deep)
                                                .whitespace_nowrap()
                                                .child(if is_installing {
                                                    zn_ui_theme::tr(zn_i18n::MsgId::FirstRunInstallingEllipsis)
                                                } else if is_active {
                                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsStatusActive)
                                                } else if is_installed {
                                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsBtnUse)
                                                } else {
                                                    zn_ui_theme::tr(zn_i18n::MsgId::CommonInstall)
                                                }),
                                        ),
                                ),
                        );
                    }
                } else if installed_count == 0 {
                    style_list = style_list.child(
                        div()
                            .px(px(7.))
                            .py(px(10.))
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteNoMatchingStyles)),
                    );
                }
            }
        }
    } else if installed_count == 0 {
        style_list = style_list.child(
            div()
                .px(px(7.))
                .py(px(10.))
                .text_size(px(11. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteNoInstalledMatch)),
        );
    }

    let mut style_list_wrap = div().relative().w_full().child(style_list);
    if let Some(thumb) = scroll_thumb_overlay(&style_picker.style_list_scroll, theme) {
        style_list_wrap = style_list_wrap.child(thumb);
    }

    style_section.child(style_list_wrap)
}

/// Shared inline Citation Settings panel rendered inside both [`EdgeCiteSidebarView`] and
/// [`super::integration_dialog::IntegrationDialogView`] (Universal Citation Picker mode).
///
/// Reads only citation & universal-picker preferences from `AppState` (zero per-frame library
/// cloning) and runs live citation previews asynchronously via `AppState::ensure_cite_preview` /
/// `AppState::refresh_cite_preview`.
#[allow(
    clippy::too_many_arguments,
    reason = "shared GPUI settings renderer threads view state, scroll handle, callbacks, and theme tokens"
)]
pub(super) fn render_standalone_cite_settings<V: 'static>(
    id_prefix: &'static str,
    state: &Entity<AppState>,
    style_picker: &mut StandaloneStylePickerState,
    settings_scroll: &ScrollHandle,
    get_picker: fn(&mut V) -> &mut StandaloneStylePickerState,
    on_style_changed: fn(&mut V, &mut Context<V>),
    theme: &ThemeTokens,
    on_back: impl Fn(&mut Window, &mut App) + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let (
        cite_engine,
        cite_style_raw,
        cite_preview_sample,
        cite_preview_pending,
        preview_citation,
        preview_bibliography,
        preview_error,
        default_format,
        hotkey_enabled,
        hotkey_label,
        pinned,
        edge_tab_enabled,
    ) = {
        let st = state.read(cx);
        let (cit, bib, err) = match st.cite_preview_active.as_ref() {
            Some(out) => (
                Some(out.citation.clone()),
                Some(out.bibliography.clone()),
                out.error.clone(),
            ),
            None => (None, None, None),
        };
        (
            st.cite_engine,
            st.cite_style.clone(),
            st.cite_preview_sample,
            st.cite_preview_pending,
            cit,
            bib,
            err,
            st.universal_picker_default_format,
            st.universal_picker_hotkey_enabled,
            st.universal_picker_hotkey.clone(),
            st.universal_picker_pinned,
            st.universal_picker_edge_tab_enabled,
        )
    };

    let active_style = normalize_style_id(&cite_style_raw);
    let effective_sample = cite_preview_sample.effective(false);
    let primary_hover = with_alpha(theme.primary, 0.08);
    let subtle_hover = with_alpha(theme.foreground, 0.08);

    // Sub-header with Back button and section title
    let back_id: SharedString = format!("{id_prefix}-settings-back-btn").into();
    let back_bar = div()
        .flex_none()
        .flex()
        .flex_col()
        .items_start()
        .gap(px(6.))
        .w_full()
        .px(px(10.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.border_soft)
        .bg(theme.section_header_bg())
        .child(
            div()
                .id(back_id)
                .debug_selector(move || format!("{id_prefix}-settings-back-btn"))
                .flex()
                .items_center()
                .gap(px(4.))
                .h(px(crate::grow(theme.scale, 26.)))
                .px(px(8.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border)
                .bg(theme.card_surface_bg())
                .cursor_pointer()
                .hover(move |s| s.bg(subtle_hover))
                .on_click(move |_ev, window, cx| on_back(window, cx))
                .child(icon("arrow-left", 13., theme.foreground))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteBackToManager)),
                ),
        )
        .child(
            div()
                .font_family(theme.font_title.clone())
                .text_size(px(13.5 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteManagerSettings)),
        );

    // 1. Citation Engine selector
    let engines: &[(&'static str, CiteEngine, &'static str, SharedString)] = &[
        (
            "rs",
            CiteEngine::CiteprocRs,
            "citeproc-rs",
            zn_ui_theme::tr(zn_i18n::MsgId::CiteEngineRecommended),
        ),
        (
            "js",
            CiteEngine::Citeproc,
            "citeproc-js",
            SharedString::from("Zotero"),
        ),
        (
            "hayagriva",
            CiteEngine::Hayagriva,
            "Hayagriva",
            zn_ui_theme::tr(zn_i18n::MsgId::CiteEngineQuick),
        ),
    ];
    let mut engine_row = div().flex().flex_row().gap(px(6.)).w_full();
    for (slug, engine, title, sub) in engines {
        let slug = *slug;
        let engine = *engine;
        let title = *title;
        let sub = sub.clone();
        let is_active = cite_engine == engine;
        let st_click = state.clone();
        let btn_id: SharedString = format!("{id_prefix}-engine-{slug}").into();
        engine_row = engine_row.child(
            div()
                .id(btn_id)
                .debug_selector(move || format!("{id_prefix}-engine-{slug}"))
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .rounded(px(theme.radius_md))
                .border_1()
                .px(px(8.))
                .py(px(6.))
                .cursor_pointer()
                .when(is_active, |d| {
                    d.bg(theme.primary_soft).border_color(theme.primary_line)
                })
                .when(!is_active, |d| {
                    d.bg(theme.card_surface_bg())
                        .border_color(theme.border)
                        .hover(move |s| s.bg(primary_hover))
                })
                .on_click(move |_ev, _window, cx| {
                    st_click.update(cx, |st, cx| {
                        st.set_cite_engine(engine, cx);
                    });
                })
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(if is_active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if is_active {
                            theme.primary_deep
                        } else {
                            theme.foreground
                        })
                        .child(title),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(10. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(sub),
                ),
        );
    }

    let engine_section = settings_section(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteEngine), theme).child(engine_row);

    // 2. Full Searchable Citation Style Picker (Installed + Zotero Style Repository)
    let style_section = render_style_picker_panel(
        id_prefix,
        state,
        style_picker,
        &active_style,
        false,
        get_picker,
        on_style_changed,
        theme,
        cx,
    );

    // 3. Live Preview card with Reference-Type chips + In-text & Bibliography preview
    let mut sample_row = div().flex().flex_wrap().gap(px(4.)).w_full();
    for &sample in CitePreviewSample::ALL_FIXED {
        let is_active = effective_sample == sample;
        let slug = sample.id_slug();
        let st_click = state.clone();
        let chip_id: SharedString = format!("{id_prefix}-sample-{slug}").into();
        sample_row = sample_row.child(
            div()
                .id(chip_id)
                .debug_selector(move || format!("{id_prefix}-sample-{slug}"))
                .flex()
                .items_center()
                .h(px(crate::grow(theme.scale, 22.)))
                .px(px(8.))
                .rounded_full()
                .border_1()
                .cursor_pointer()
                .when(is_active, |d| {
                    d.bg(theme.primary_soft).border_color(theme.primary_line)
                })
                .when(!is_active, |d| {
                    d.bg(theme.background)
                        .border_color(theme.border)
                        .hover(move |s| s.bg(primary_hover))
                })
                .on_click(move |_ev, _window, cx| {
                    st_click.update(cx, |st, cx| {
                        st.set_cite_preview_sample(sample, cx);
                    });
                })
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(if is_active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_active {
                            theme.primary_deep
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(sample.label_tr()),
                ),
        );
    }

    let preview_output = if let Some(err) = preview_error {
        div()
            .rounded(px(theme.radius_sm))
            .border_1()
            .border_color(with_alpha(theme.destructive, 0.35))
            .bg(with_alpha(theme.destructive, 0.08))
            .p(px(8.))
            .text_size(px(11.5 * theme.scale))
            .text_color(theme.destructive)
            .child(SharedString::from(err))
            .into_any_element()
    } else if preview_citation.is_none() && preview_bibliography.is_none() {
        div()
            .py(px(6.))
            .text_size(px(11.5 * theme.scale))
            .text_color(theme.muted_foreground)
            .child(if cite_preview_pending {
                zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteFormatting)
            } else {
                zn_ui_theme::tr(zn_i18n::MsgId::CitePreviewPending)
            })
            .into_any_element()
    } else {
        let cit_raw = preview_citation.unwrap_or_default();
        let bib_raw = preview_bibliography.unwrap_or_default();
        let cit_empty = cit_raw.trim().is_empty();
        let bib_lines: Vec<String> = bib_raw
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();

        let mut bib_col = div().flex().flex_col().gap(px(4.));
        if bib_lines.is_empty() {
            bib_col = bib_col.child(
                div()
                    .font_family(theme.font_title.clone())
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteNoBib)),
            );
        } else {
            for line in bib_lines {
                bib_col = bib_col.child(
                    div()
                        .font_family(theme.font_title.clone())
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.foreground)
                        .child(SharedString::from(line)),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteInText)),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(if cit_empty {
                                theme.muted_foreground
                            } else {
                                theme.foreground
                            })
                            .child(if cit_empty {
                                zn_ui_theme::tr(zn_i18n::MsgId::CiteNoInText)
                            } else {
                                SharedString::from(cit_raw)
                            }),
                    ),
            )
            .child(div().w_full().h(px(1.)).bg(theme.border_soft))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteBibliography)),
                    )
                    .child(bib_col),
            )
            .into_any_element()
    };

    let preview_header = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteLivePreview)),
        )
        .when(cite_preview_pending, |d| {
            d.child(
                div()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded_full()
                    .bg(theme.muted)
                    .text_size(px(10. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteFormatting)),
            )
        });

    let preview_section = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .w_full()
        .child(preview_header)
        .child(
            div()
                .debug_selector(move || format!("{id_prefix}-live-preview-card"))
                .flex()
                .flex_col()
                .gap(px(8.))
                .w_full()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.card_surface_bg())
                .p(px(10.))
                .child(sample_row)
                .child(preview_output),
        );

    // 4. Default Copy Format pills (all 5 UniversalCiteFormat variants)
    let mut fmt_pills = div().flex().flex_wrap().gap(px(5.)).w_full();
    for fmt in UniversalCiteFormat::ALL {
        let is_active = fmt == default_format;
        let slug = fmt.id();
        let st_click = state.clone();
        let pill_id: SharedString = format!("{id_prefix}-fmt-{slug}").into();
        fmt_pills = fmt_pills.child(
            div()
                .id(pill_id)
                .debug_selector(move || format!("{id_prefix}-fmt-{slug}"))
                .flex()
                .items_center()
                .h(px(crate::grow(theme.scale, 26.)))
                .px(px(9.))
                .rounded(px(theme.radius_sm))
                .border_1()
                .cursor_pointer()
                .when(is_active, |d| {
                    d.bg(theme.primary_soft).border_color(theme.primary_line)
                })
                .when(!is_active, |d| {
                    d.bg(theme.card_surface_bg())
                        .border_color(theme.border)
                        .hover(move |s| s.bg(primary_hover))
                })
                .on_click(move |_ev, _window, cx| {
                    st_click.update(cx, |st, cx| {
                        st.set_universal_picker_default_format(fmt, cx);
                    });
                })
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(if is_active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if is_active {
                            theme.primary_deep
                        } else {
                            theme.secondary_foreground
                        })
                        .whitespace_nowrap()
                        .child(zn_ui_state::universal_cite_format_label(fmt).to_string()),
                ),
        );
    }

    let format_section = settings_section(zn_ui_theme::tr(zn_i18n::MsgId::CiteSetDefaultCopyFmt), theme)
        .child(fmt_pills)
        .child(
            div()
                .text_size(px(10.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(default_format.hint()),
        );

    // 5. Standalone & Window Behavior toggles
    let st_hotkey = state.clone();
    let st_pin = state.clone();
    let st_edge = state.clone();

    let hotkey_subtitle = if hotkey_label.trim().is_empty() {
        zn_ui_theme::tr(zn_i18n::MsgId::CiteSetGlobalShortcutDesc).to_string()
    } else {
        hotkey_label
    };
    let hotkey_toggle_id: SharedString = format!("{id_prefix}-toggle-hotkey").into();
    let pin_toggle_id: SharedString = format!("{id_prefix}-toggle-pin").into();
    let edge_toggle_id: SharedString = format!("{id_prefix}-toggle-edge-tab").into();

    let behavior_card = div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card_surface_bg())
        .px(px(10.))
        .child(settings_toggle_row(
            zn_ui_theme::tr(zn_i18n::MsgId::CiteSetGlobalShortcut),
            &hotkey_subtitle,
            false,
            toggle_switch(hotkey_toggle_id, hotkey_enabled, theme)
                .debug_selector(move || format!("{id_prefix}-toggle-hotkey"))
                .on_click(move |_ev, _window, cx| {
                    st_hotkey.update(cx, |st, cx| {
                        let next = !st.universal_picker_hotkey_enabled;
                        st.set_universal_picker_hotkey_enabled(next, cx);
                    });
                })
                .into_any_element(),
            theme,
        ))
        .child(settings_toggle_row(
            zn_ui_theme::tr(zn_i18n::MsgId::CiteSetPinOnTop),
            zn_ui_theme::tr(zn_i18n::MsgId::CiteSetPinOnTopDesc).as_ref(),
            false,
            toggle_switch(pin_toggle_id, pinned, theme)
                .debug_selector(move || format!("{id_prefix}-toggle-pin"))
                .on_click(move |_ev, _window, cx| {
                    st_pin.update(cx, |st, cx| {
                        let next = !st.universal_picker_pinned;
                        st.set_universal_picker_pinned(next, cx);
                    });
                })
                .into_any_element(),
            theme,
        ))
        .child(settings_toggle_row(
            zn_ui_theme::tr(zn_i18n::MsgId::CiteSetRightEdgeTab),
            zn_ui_theme::tr(zn_i18n::MsgId::CiteSetRightEdgeTabDesc).as_ref(),
            true,
            toggle_switch(edge_toggle_id, edge_tab_enabled, theme)
                .debug_selector(move || format!("{id_prefix}-toggle-edge-tab"))
                .on_click(move |_ev, _window, cx| {
                    st_edge.update(cx, |st, cx| {
                        let next = !st.universal_picker_edge_tab_enabled;
                        st.set_universal_picker_edge_tab_enabled(next, cx);
                    });
                })
                .into_any_element(),
            theme,
        ));

    let behavior_section = settings_section(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteStandaloneWindow), theme).child(behavior_card);

    let scroll_id: SharedString = format!("{id_prefix}-settings-scroll").into();
    let scroll_body = div()
        .id(scroll_id)
        .occlude()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .track_scroll(settings_scroll)
        .pl(px(10.))
        .pr(px(12.))
        .py(px(10.))
        .gap(px(12.))
        .child(engine_section)
        .child(style_section)
        .child(preview_section)
        .child(format_section)
        .child(behavior_section);

    let mut scroll_wrap = div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .child(scroll_body);
    if let Some(thumb) = scroll_thumb_overlay(settings_scroll, theme) {
        scroll_wrap = scroll_wrap.child(thumb);
    }

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(back_bar)
        .child(scroll_wrap)
        .into_any_element()
}

fn settings_section(title: impl Into<SharedString>, theme: &ThemeTokens) -> gpui::Div {
    let title = title.into();
    div().flex().flex_col().gap(px(6.)).w_full().child(
        div()
            .text_size(px(11. * theme.scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.muted_foreground)
            .child(title),
    )
}

fn settings_toggle_row(
    label: impl Into<SharedString>,
    subtitle: &str,
    last: bool,
    control: AnyElement,
    theme: &ThemeTokens,
) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .py(px(8.))
        .when(!last, |d| d.border_b_1().border_color(theme.border_soft))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(1.))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(label.into()),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(subtitle.to_owned())),
                ),
        )
        .child(control)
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
    style_picker: StandaloneStylePickerState,
    results_scroll: ScrollHandle,
    settings_scroll: ScrollHandle,
    format: UniversalCiteFormat,
    format_dropdown_open: bool,
    style_dropdown_open: bool,
    layer_surface: bool,
    input_region: Option<gpui::Bounds<gpui::Pixels>>,
    resize: Option<SidebarDrag>,
    cluster: Vec<ClusterItem>,
    live_copied_text: Option<String>,
    copied_flash: Option<String>,
    copied_flash_seq: u64,
    last_copied: Option<String>,
    needs_input_focus: bool,
    needs_settings_focus: bool,
    needs_style_search_focus: bool,
    settings_open: bool,
    was_open: bool,
    cached_query: String,
    cached_items_rev: u64,
    cached_items_len: usize,
    cached_matches: Vec<ItemSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EdgeCiteSidebarObserveSnapshot {
    is_open: bool,
    focus_on_open: bool,
    effective_format: UniversalCiteFormat,
    sidebar_width_bits: u32,
    pinned: bool,
    cite_style: String,
    latex_command: String,
    items_rev: u64,
    items_len: usize,
    cite_engine: CiteEngine,
    cite_preview_sample: CitePreviewSample,
    cite_preview_pending: bool,
    cite_preview_hash: u64,
    default_format: UniversalCiteFormat,
    hotkey_enabled: bool,
    hotkey: String,
    edge_tab_enabled: bool,
    theme_sig: u64,
}

impl EdgeCiteSidebarObserveSnapshot {
    fn from_state(st: &AppState, theme: Option<&ThemeTokens>) -> Self {
        let is_open = st.edge_cite_sidebar_open;
        let focus_on_open = st.edge_cite_sidebar_focus_on_open;
        let effective_format = st.effective_universal_picker_format();
        if !is_open {
            return Self {
                is_open: false,
                focus_on_open,
                effective_format,
                sidebar_width_bits: 0,
                pinned: false,
                cite_style: String::new(),
                latex_command: String::new(),
                items_rev: 0,
                items_len: 0,
                cite_engine: CiteEngine::default(),
                cite_preview_sample: CitePreviewSample::default(),
                cite_preview_pending: false,
                cite_preview_hash: 0,
                default_format: UniversalCiteFormat::default(),
                hotkey_enabled: false,
                hotkey: String::new(),
                edge_tab_enabled: false,
                theme_sig: 0,
            };
        }
        let cite_preview_hash = match st.cite_preview_active.as_ref() {
            Some(out) => {
                let mut h = DefaultHasher::new();
                out.citation.hash(&mut h);
                out.bibliography.hash(&mut h);
                out.error.hash(&mut h);
                h.finish()
            }
            None => 0,
        };
        Self {
            is_open: true,
            focus_on_open,
            effective_format,
            sidebar_width_bits: st.edge_cite_sidebar_width.to_bits(),
            pinned: st.universal_picker_pinned,
            cite_style: st.cite_style.clone(),
            latex_command: st.universal_picker_latex_command.clone(),
            items_rev: st.list_rows_revision(),
            items_len: st.items.len(),
            cite_engine: st.cite_engine,
            cite_preview_sample: st.cite_preview_sample,
            cite_preview_pending: st.cite_preview_pending,
            cite_preview_hash,
            default_format: st.universal_picker_default_format,
            hotkey_enabled: st.universal_picker_hotkey_enabled,
            hotkey: st.universal_picker_hotkey.clone(),
            edge_tab_enabled: st.universal_picker_edge_tab_enabled,
            theme_sig: crate::sidebar::hash_theme_sig(st, theme),
        }
    }
}

impl EdgeCiteSidebarView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let search_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteSearchLibrary), cx)
                .with_bordered()
                .with_font_size(12.5)
        });
        let style_picker =
            StandaloneStylePickerState::new(|this: &mut Self, cx| this.handle_escape(cx), cx);

        let (initial_format, initial_open, initial_focus_on_open) = {
            let st = state.read(cx);
            (
                st.effective_universal_picker_format(),
                st.edge_cite_sidebar_open,
                st.edge_cite_sidebar_focus_on_open,
            )
        };

        let mut last_snapshot = EdgeCiteSidebarObserveSnapshot::from_state(
            state.read(cx),
            cx.try_global::<ThemeTokens>(),
        );
        cx.observe(&state, move |this, state_entity, cx| {
            zn_ui_theme::hot_call(|| {
                let next = EdgeCiteSidebarObserveSnapshot::from_state(
                    state_entity.read(cx),
                    cx.try_global::<ThemeTokens>(),
                );
                if this.format != next.effective_format {
                    this.format = next.effective_format;
                }
                if next.is_open && !this.was_open {
                    this.needs_input_focus = next.focus_on_open;
                    this.copied_flash = None;
                }
                this.was_open = next.is_open;
                if next != last_snapshot {
                    let should_notify = next.is_open || last_snapshot.is_open;
                    last_snapshot = next;
                    if should_notify {
                        cx.notify();
                    }
                }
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
            style_picker,
            results_scroll: ScrollHandle::new(),
            settings_scroll: ScrollHandle::new(),
            format: initial_format,
            format_dropdown_open: false,
            style_dropdown_open: false,
            layer_surface: false,
            input_region: None,
            resize: None,
            cluster: Vec::new(),
            live_copied_text: None,
            copied_flash: None,
            copied_flash_seq: 0,
            last_copied: None,
            needs_input_focus: initial_open && initial_focus_on_open,
            needs_settings_focus: false,
            needs_style_search_focus: false,
            settings_open: false,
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

    pub fn style_search_focus_handle(&self, cx: &App) -> FocusHandle {
        self.style_picker.focus_handle(cx)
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

    pub fn set_style_search_query_for_test(
        &mut self,
        q: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.style_picker.style_search_input.update(cx, |inp, cx| {
            inp.set_text(q.to_owned(), cx);
        });
        cx.notify();
    }

    pub fn last_copied_for_test(&self) -> Option<&str> {
        self.last_copied.as_deref()
    }

    pub fn live_copied_text_for_test(&self) -> Option<&str> {
        self.live_copied_text.as_deref()
    }

    pub fn format_for_test(&self) -> UniversalCiteFormat {
        self.format
    }

    pub fn settings_open_for_test(&self) -> bool {
        self.settings_open
    }

    pub fn format_dropdown_open_for_test(&self) -> bool {
        self.format_dropdown_open
    }

    pub fn style_dropdown_open_for_test(&self) -> bool {
        self.style_dropdown_open
    }

    fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_open = !self.settings_open;
        self.format_dropdown_open = false;
        self.style_dropdown_open = false;
        if self.settings_open {
            self.needs_settings_focus = true;
            self.needs_style_search_focus = false;
            self.style_picker
                .ensure_repo_loaded_if_cached(|this: &mut Self| &mut this.style_picker, cx);
            self.state.update(cx, |st, cx| st.ensure_cite_preview(cx));
        } else {
            self.needs_input_focus = true;
            self.needs_style_search_focus = false;
        }
        cx.notify();
    }

    fn toggle_format_dropdown(&mut self, cx: &mut Context<Self>) {
        self.format_dropdown_open = !self.format_dropdown_open;
        self.style_dropdown_open = false;
        cx.notify();
    }

    fn toggle_style_dropdown(&mut self, cx: &mut Context<Self>) {
        self.style_dropdown_open = !self.style_dropdown_open;
        self.format_dropdown_open = false;
        if self.style_dropdown_open {
            self.needs_style_search_focus = true;
            self.style_picker
                .ensure_repo_loaded_if_cached(|this: &mut Self| &mut this.style_picker, cx);
            self.state.update(cx, |st, cx| st.ensure_cite_preview(cx));
        } else {
            self.needs_input_focus = true;
            self.needs_style_search_focus = false;
        }
        cx.notify();
    }

    fn on_cite_style_changed(&mut self, cx: &mut Context<Self>) {
        if !self.cluster.is_empty() {
            self.sync_cluster_to_clipboard(cx);
        }
        cx.notify();
    }

    fn on_quick_style_selected(&mut self, cx: &mut Context<Self>) {
        self.style_dropdown_open = false;
        self.needs_input_focus = true;
        self.needs_style_search_focus = false;
        self.on_cite_style_changed(cx);
    }

    /// Keep the Wayland surface fixed and resize only its right-aligned content.
    #[cfg(target_os = "linux")]
    pub fn with_layer_surface(mut self) -> Self {
        self.layer_surface = true;
        self
    }

    pub fn is_layer_surface(&self) -> bool {
        self.layer_surface
    }

    /// Collapse to the edge tab when the person clicks another window, unless pinned. A sidebar
    /// that opened without taking focus stays until it has been used once.
    pub fn collapse_on_click_away(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut was_active = window.is_window_active();
        cx.observe_window_activation(window, move |this, window, cx| {
            zn_ui_theme::hot_call(|| {
                let active = window.is_window_active();
                let left = std::mem::replace(&mut was_active, active) && !active;
                if left && !this.state.read(cx).universal_picker_pinned {
                    this.state
                        .update(cx, |st, cx| st.set_edge_cite_sidebar_open(false, cx));
                }
            });
        })
        .detach();
    }

    fn panel_width(&self, window: &Window, cx: &App) -> f32 {
        let surface_w = f32::from(window.viewport_size().width);
        if surface_w <= 0.0 {
            return self.state.read(cx).edge_cite_sidebar_width;
        }
        if !self.layer_surface {
            return surface_w;
        }
        self.resize
            .as_ref()
            .map_or_else(|| self.state.read(cx).edge_cite_sidebar_width, |d| d.width)
            .round()
            .min(surface_w)
    }

    fn apply_sidebar_width(&mut self, target_w: f32, window: &mut Window, cx: &mut Context<Self>) {
        let clamped = target_w.clamp(EDGE_CITE_SIDEBAR_MIN_W, EDGE_CITE_SIDEBAR_MAX_W);
        self.resize = None;
        let cur_h = window.bounds().size.height;
        if !self.layer_surface && f32::from(cur_h) > 0.0 {
            window.resize(gpui::size(px(clamped), cur_h));
        }
        self.state.update(cx, |st, cx| {
            st.set_edge_cite_sidebar_width(clamped, cx);
        });
        cx.notify();
    }

    fn cycle_sidebar_width(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let width = if self.layer_surface {
            self.state.read(cx).edge_cite_sidebar_width
        } else {
            self.panel_width(window, cx)
        };
        self.apply_sidebar_width(next_sidebar_width(width), window, cx);
    }

    fn on_resize_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if ev.click_count >= 2 {
            self.apply_sidebar_width(EDGE_CITE_SIDEBAR_W, window, cx);
            return;
        }
        if !self.layer_surface && !cfg!(target_arch = "wasm32") {
            window.start_window_resize(gpui::ResizeEdge::Left);
            return;
        }
        self.resize = Some(SidebarDrag::start(
            window.viewport_size().width.into(),
            self.panel_width(window, cx),
            ev.position.x.into(),
        ));
        cx.notify();
    }

    fn on_resize_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if ev.pressed_button == Some(MouseButton::Left) {
            self.update_resize(ev.position.x.into(), window, cx);
        } else {
            self.finish_resize(cx);
        }
    }

    fn update_resize(&mut self, x: f32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.resize else {
            return;
        };
        cx.stop_propagation();
        let viewport = window.viewport_size();
        let width = drag.width_at(viewport.width.into(), x);
        if width != drag.width {
            drag.width = width;
            #[cfg(target_arch = "wasm32")]
            window.resize(gpui::size(px(width), viewport.height));
            cx.notify();
        }
    }

    fn finish_resize(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.resize.take() else {
            return;
        };
        self.state.update(cx, |st, cx| {
            st.set_edge_cite_sidebar_width(drag.width, cx);
        });
        cx.notify();
    }

    // Div::on_mouse_move requires a hovered hitbox. Install capture listeners even
    // before the press so a fast drag can leave the panel before the next paint.
    fn resize_listeners(cx: &Context<Self>) -> impl IntoElement + use<> {
        let on_move = cx.listener(Self::on_resize_move);
        let on_up = cx.listener(|this, ev: &MouseUpEvent, window, cx| {
            this.update_resize(ev.position.x.into(), window, cx);
            this.finish_resize(cx);
        });
        let on_exit = cx.listener(|this, _: &gpui::MouseExitEvent, _, cx| this.finish_resize(cx));
        gpui::canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                    if phase.capture() {
                        on_move(ev, window, cx);
                    }
                });
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                    if phase.capture() && ev.button == MouseButton::Left {
                        on_up(ev, window, cx);
                    }
                });
                window.on_mouse_event(move |ev: &gpui::MouseExitEvent, phase, window, cx| {
                    if phase.capture() {
                        on_exit(ev, window, cx);
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }

    fn set_format(&mut self, format: UniversalCiteFormat, cx: &mut Context<Self>) {
        if self.format == format {
            return;
        }
        self.format = format;
        self.state.update(cx, |st, cx| {
            st.set_universal_picker_last_format(format, cx);
        });
        if !self.cluster.is_empty() {
            self.sync_cluster_to_clipboard(cx);
        }
        cx.notify();
    }

    fn handle_escape(&mut self, cx: &mut Context<Self>) {
        if self.format_dropdown_open || self.style_dropdown_open {
            self.format_dropdown_open = false;
            self.style_dropdown_open = false;
            self.needs_input_focus = true;
            self.needs_style_search_focus = false;
            cx.notify();
            return;
        }
        if self.settings_open {
            self.settings_open = false;
            self.needs_input_focus = true;
            self.needs_style_search_focus = false;
            cx.notify();
            return;
        }
        if self.state.read(cx).universal_picker_pinned {
            self.cluster.clear();
            self.live_copied_text = None;
            self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
            cx.notify();
        } else {
            self.state.update(cx, |st, cx| {
                st.set_edge_cite_sidebar_open(false, cx);
            });
        }
    }

    fn sync_cluster_to_clipboard(&mut self, cx: &mut Context<Self>) {
        if self.cluster.is_empty() {
            self.live_copied_text = None;
            return;
        }
        let items = self.cluster_universal_items();
        let format = self.format;
        match self.state.update(cx, |st, cx| {
            st.sync_universal_cluster_to_clipboard(&items, format, cx)
        }) {
            Ok(output) => {
                self.last_copied = Some(output.plain.clone());
                self.live_copied_text = Some(output.plain);
            }
            Err(_) => {
                self.live_copied_text = None;
            }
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
        self.sync_cluster_to_clipboard(cx);
        cx.notify();
    }

    fn remove_cluster_item(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.cluster.len() {
            self.cluster.remove(idx);
            if self.cluster.is_empty() {
                self.live_copied_text = None;
            } else {
                self.sync_cluster_to_clipboard(cx);
            }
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
            UniversalCiteFormat::PlainText => zn_ui_theme::tf(
                zn_i18n::MsgId::CiteFmtDetailPlain,
                &[("style", zn_i18n::Arg::Text(&style))],
            )
            .to_string(),
            UniversalCiteFormat::Formatted => zn_ui_theme::tf(
                zn_i18n::MsgId::CiteFmtDetailRich,
                &[("style", zn_i18n::Arg::Text(&style))],
            )
            .to_string(),
            UniversalCiteFormat::Bibliography => zn_ui_theme::tf(
                zn_i18n::MsgId::CiteFmtDetailBib,
                &[("style", zn_i18n::Arg::Text(&style))],
            )
            .to_string(),
        })
    }

    fn insert_cluster_or_top_match(&mut self, cx: &mut Context<Self>) {
        if !self.cluster.is_empty() {
            let items = self.cluster_universal_items();
            self.insert_items(&items, true, cx);
            return;
        }
        if let Some(first) = self.cached_matches.first().cloned() {
            self.insert_single_item(&first, cx);
        }
    }

    fn insert_single_item(&mut self, item: &ItemSummary, cx: &mut Context<Self>) {
        let single = [item_to_universal(item)];
        self.insert_items(&single, false, cx);
    }

    fn insert_items(
        &mut self,
        items: &[UniversalCiteItem],
        clear_cluster: bool,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let format = self.format;
        let was_pinned = self.state.read(cx).universal_picker_pinned;
        let res = self.state.update(cx, |st, cx| {
            st.sync_universal_cluster_to_clipboard(items, format, cx)
        });
        match res {
            Ok(output) => {
                self.last_copied = Some(output.plain.clone());
                self.copied_flash = Some(truncate_chars(&output.plain, 64));
                self.copied_flash_seq = self.copied_flash_seq.wrapping_add(1);
                let flash_seq = self.copied_flash_seq;
                if clear_cluster {
                    self.cluster.clear();
                    self.live_copied_text = None;
                }
                self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
                self.state.update(cx, |st, cx| {
                    // Always yield OS/Wayland focus briefly so the paste lands in the underlying
                    // editor; when pinned, `trigger_system_paste_and_reopen` reopens the sidebar
                    // with `focus: false` so it stays docked without stealing keyboard focus.
                    st.set_edge_cite_sidebar_open(false, cx);
                    st.trigger_system_paste_and_reopen(140, was_pinned, cx);
                });
                cx.notify();

                let clear_delay = if was_pinned { 1600 } else { 320 };
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(clear_delay))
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
            }
            Err(err) => {
                self.state.update(cx, |st, cx| {
                    st.toast(
                        zn_ui_theme::tr(zn_i18n::MsgId::CiteToastInsertFailed),
                        Some(err.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                });
            }
        }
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
                    self.live_copied_text = None;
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
                        zn_ui_theme::tr(zn_i18n::MsgId::CiteToastCopyFailed),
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
            if (self.settings_open || self.style_dropdown_open) && self.needs_style_search_focus {
                self.needs_style_search_focus = false;
                let fh = self.style_search_focus_handle(cx);
                window.focus(&fh, cx);
            } else if self.settings_open && self.needs_settings_focus {
                self.needs_settings_focus = false;
                let fh = self.focus_handle.clone();
                window.focus(&fh, cx);
            } else if !self.settings_open && !self.style_dropdown_open && self.needs_input_focus {
                self.needs_input_focus = false;
                let fh = self.input_focus_handle(cx);
                window.focus(&fh, cx);
            }

            let theme = cx.global::<ThemeTokens>().clone();
            let settings_open = self.settings_open;
            let sidebar_w = self.panel_width(window, cx);
            let is_resizing = self.resize.is_some();
            if self.layer_surface {
                let viewport = window.viewport_size();
                // Let clicks through the transparent gutter. During a grab, keep the
                // whole surface live without committing a new region on every motion.
                let region = (!is_resizing).then(|| {
                    gpui::Bounds::new(
                        gpui::point(viewport.width - px(sidebar_w), px(0.)),
                        gpui::size(px(sidebar_w), viewport.height),
                    )
                });
                if region != self.input_region {
                    window.set_input_region(region.as_ref().map(std::slice::from_ref));
                    self.input_region = region;
                }
            }
            let (pinned, cite_style, latex_cmd, query) = if settings_open {
                let st = self.state.read(cx);
                (
                    st.universal_picker_pinned,
                    String::new(),
                    String::new(),
                    String::new(),
                )
            } else {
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
                (pinned, cite_style, latex_cmd, query)
            };
            let compact_header = sidebar_w < 460.0;

            let surface_alpha = theme.floating_surface_alpha();
            let subtle_hover = with_alpha(theme.foreground, 0.08);
            let primary_hover = with_alpha(theme.primary, 0.08);
            let danger_hover = with_alpha(theme.destructive, 0.12);
            let resize_accent = theme.primary_line;
            let resize_handle = div()
                .id("edge-cite-resize-handle")
                .debug_selector(|| "edge-cite-resize-handle".into())
                .tooltip(cite_settings_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChromeEdgeTipResize),
                ))
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(6.))
                .cursor(CursorStyle::ResizeLeftRight)
                .when(is_resizing, |d| d.bg(with_alpha(resize_accent, 0.35)))
                .hover(move |s| s.bg(with_alpha(resize_accent, 0.35)))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_resize_mouse_down))
                .when(self.layer_surface || cfg!(target_arch = "wasm32"), |d| {
                    d.child(Self::resize_listeners(cx))
                })
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(px(2.))
                        .when(is_resizing, |d| d.bg(resize_accent)),
                );
            let root = div()
                .id("edge-cite-sidebar-root")
                .debug_selector(|| "edge-cite-sidebar-root".into())
                .track_focus(&self.focus_handle)
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .border_l_1()
                .border_color(theme.border)
                .bg(with_alpha(theme.popover, surface_alpha))
                .text_color(theme.popover_foreground)
                .font_family(theme.font_sans.clone())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        if this.format_dropdown_open || this.style_dropdown_open {
                            this.format_dropdown_open = false;
                            this.style_dropdown_open = false;
                            cx.notify();
                        }
                    }),
                );
            let layer_surface = self.layer_surface;
            let gutter = window.viewport_size().width - px(sidebar_w);
            let wrap_panel = |panel: AnyElement| {
                if layer_surface {
                    div().size_full().pl(gutter).child(panel).into_any_element()
                } else {
                    panel
                }
            };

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
            let gear_bg = if settings_open {
                theme.primary_soft
            } else {
                theme.card_surface_bg()
            };
            let gear_border = if settings_open {
                theme.primary_line
            } else {
                theme.border
            };
            let gear_icon_fg = if settings_open {
                theme.primary_deep
            } else {
                theme.muted_foreground
            };

            let refresh_btn = div()
                .id("edge-cite-refresh-clipboard-btn")
                .debug_selector(|| "edge-cite-refresh-clipboard-btn".into())
                .tooltip(cite_settings_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteRefreshClipboardTip)))
                .flex()
                .items_center()
                .justify_center()
                .when(compact_header, |d| d.size(px(26.)))
                .when(!compact_header, |d| d.gap(px(4.)).h(px(26.)).px(px(6.)))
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
                .when(!compact_header, |d| {
                    d.child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteRefresh)),
                    )
                });

            let pin_tooltip = if pinned {
                zn_ui_theme::tr(zn_i18n::MsgId::CitePinTipPinned)
            } else {
                zn_ui_theme::tr(zn_i18n::MsgId::CitePinTipUnpinned)
            };
            let pin_btn = div()
                .id("edge-cite-pin-btn")
                .debug_selector(|| "edge-cite-pin-btn".into())
                .tooltip(cite_settings_tooltip(pin_tooltip))
                .flex()
                .items_center()
                .justify_center()
                .when(compact_header, |d| d.size(px(26.)))
                .when(!compact_header, |d| d.gap(px(4.)).h(px(26.)).px(px(6.)))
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
                .when(!compact_header, |d| {
                    d.child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if pinned {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(pin_fg)
                            .whitespace_nowrap()
                            .child(if pinned {
                        zn_ui_theme::tr(zn_i18n::MsgId::ItemMenuPinned)
                    } else {
                        zn_ui_theme::tr(zn_i18n::MsgId::ChromeCitePin)
                    }),
                    )
                });

            let width_btn = div()
                .id("edge-cite-width-btn")
                .debug_selector(|| "edge-cite-width-btn".into())
                .tooltip(cite_settings_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChromeEdgeTipCycleWidth),
                ))
                .flex()
                .size(px(26.))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border)
                .bg(theme.card_surface_bg())
                .cursor_pointer()
                .hover(move |s| s.bg(primary_hover))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.cycle_sidebar_width(window, cx);
                }))
                .child(icon("arrow-left-right", 12.5, theme.muted_foreground));

            let header = div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .w_full()
                .pl(px(12.))
                .pr(px(10.))
                .py(px(10.))
                .bg(theme.section_header_bg())
                .border_b_1()
                .border_color(theme.section_header_border())
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .gap(px(4.))
                        .min_w_0()
                        .child(
                            div()
                                .id("edge-cite-collapse-btn")
                                .debug_selector(|| "edge-cite-collapse-btn".into())
                                .tooltip(cite_settings_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteCollapseEdge)))
                                .flex_none()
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
                        .child(icon("quote", 13.5, theme.primary_deep))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .font_family(theme.font_title.clone())
                                .text_size(px(13.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteManager)),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(refresh_btn)
                        .child(width_btn)
                        .child(pin_btn)
                        .child(
                            div()
                                .id("edge-cite-settings-btn")
                                .debug_selector(|| "edge-cite-settings-btn".into())
                                .tooltip(cite_settings_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteManagerSettingsTip)))
                                .flex()
                                .size(px(26.))
                                .items_center()
                                .justify_center()
                                .rounded(px(theme.radius_md))
                                .border_1()
                                .border_color(gear_border)
                                .bg(gear_bg)
                                .cursor_pointer()
                                .when(!settings_open, |d| d.hover(move |s| s.bg(primary_hover)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_settings(cx);
                                }))
                                .child(icon("settings", 13., gear_icon_fg)),
                        )
                        .child(
                            div()
                                .id("edge-cite-disable-btn")
                                .debug_selector(|| "edge-cite-disable-btn".into())
                                .tooltip(cite_settings_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteHideManager)))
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

            if settings_open {
                let view = cx.entity();
                let settings_body = render_standalone_cite_settings(
                    "edge-cite",
                    &self.state,
                    &mut self.style_picker,
                    &self.settings_scroll,
                    |this: &mut Self| &mut this.style_picker,
                    Self::on_cite_style_changed,
                    &theme,
                    move |_window, cx| {
                        view.update(cx, |this, cx| {
                            this.settings_open = false;
                            this.needs_input_focus = true;
                            this.needs_style_search_focus = false;
                            cx.notify();
                        });
                    },
                    cx,
                );
                let panel = root
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                        if ev.keystroke.key == "escape" {
                            this.handle_escape(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(header)
                    .child(settings_body)
                    .child(resize_handle);
                return wrap_panel(panel.into_any_element());
            }

            // Single crisp control row: Format dropdown (left) + Style dropdown (right)
            let active_fmt = self.format;
            let fmt_open = self.format_dropdown_open;
            let style_open = self.style_dropdown_open;

            let format_dropdown_btn = div()
                .id("edge-cite-format-dropdown-btn")
                .debug_selector(|| "edge-cite-format-dropdown-btn".into())
                .tooltip(cite_settings_tooltip(zn_ui_theme::tf(
                    zn_i18n::MsgId::CiteFormatTip,
                    &[("alt", zn_i18n::Arg::Ltr(alt_key_name()))],
                )))
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(4.))
                .h(px(crate::grow(theme.scale, 30.)))
                .px(px(8.))
                .rounded(px(theme.radius_md))
                .border_1()
                .when(fmt_open, |d| {
                    d.bg(theme.primary_soft).border_color(theme.primary_line)
                })
                .when(!fmt_open, |d| {
                    d.bg(theme.card_surface_bg())
                        .border_color(theme.border)
                        .hover(move |s| s.bg(primary_hover))
                })
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_format_dropdown(cx);
                }))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if fmt_open {
                            theme.primary_deep
                        } else {
                            theme.foreground
                        })
                        .child(zn_ui_state::universal_cite_format_label(active_fmt).to_string()),
                )
                .child(icon(
                    if fmt_open {
                        "chevron-up"
                    } else {
                        "chevron-down"
                    },
                    11.5,
                    if fmt_open {
                        theme.primary_deep
                    } else {
                        theme.muted_foreground
                    },
                ));

            let active_style_label = short_style_label(&cite_style);
            let active_style_btn = div()
                .id("edge-cite-active-style-btn")
                .debug_selector(|| "edge-cite-active-style-btn".into())
                .tooltip(cite_settings_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChromeEdgeTipSwitchStyle),
                ))
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(4.))
                .h(px(crate::grow(theme.scale, 30.)))
                .px(px(8.))
                .rounded(px(theme.radius_md))
                .border_1()
                .when(style_open, |d| {
                    d.bg(theme.primary_soft).border_color(theme.primary_line)
                })
                .when(!style_open, |d| {
                    d.bg(theme.card_surface_bg())
                        .border_color(theme.border)
                        .hover(move |s| s.bg(primary_hover))
                })
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_style_dropdown(cx);
                }))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if style_open {
                            theme.primary_deep
                        } else {
                            theme.foreground
                        })
                        .child(SharedString::from(active_style_label)),
                )
                .child(icon(
                    if style_open {
                        "chevron-up"
                    } else {
                        "chevron-down"
                    },
                    11.5,
                    if style_open {
                        theme.primary_deep
                    } else {
                        theme.muted_foreground
                    },
                ));

            let dropdown_w = (sidebar_w - 22.0).max(260.0);
            let mut format_and_style_row = div()
                .relative()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .w_full()
                .child(format_dropdown_btn)
                .child(active_style_btn);

            if fmt_open {
                let mut menu = div()
                    .id("edge-cite-format-dropdown-menu")
                    .debug_selector(|| "edge-cite-format-dropdown-menu".into())
                    .occlude()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .w(px(dropdown_w))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .shadow(theme.raised_shadow())
                    .p(px(4.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                for (idx, fmt) in UniversalCiteFormat::ALL.iter().copied().enumerate() {
                    let is_sel = fmt == active_fmt;
                    menu = menu.child(
                        div()
                            .id(("edge-cite-fmt", idx))
                            .debug_selector(move || format!("edge-cite-fmt-{idx}"))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(px(theme.radius_sm))
                            .cursor_pointer()
                            .when(is_sel, |d| d.bg(theme.primary_soft))
                            .when(!is_sel, |d| d.hover(move |s| s.bg(primary_hover)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_format(fmt, cx);
                                this.format_dropdown_open = false;
                                this.needs_input_focus = true;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .text_size(px(11.5 * theme.scale))
                                            .font_weight(if is_sel {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::MEDIUM
                                            })
                                            .text_color(if is_sel {
                                                theme.primary_deep
                                            } else {
                                                theme.foreground
                                            })
                                            .child(zn_ui_state::universal_cite_format_label(fmt).to_string()),
                                    )
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(10. * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child(format_dropdown_hint(fmt)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(10. * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .whitespace_nowrap()
                                            .child(SharedString::from(format!(
                                                "{}+{}",
                                                alt_key_name(),
                                                fmt.shortcut_digit()
                                            ))),
                                    )
                                    .when(is_sel, |d| {
                                        d.child(icon("check", 12., theme.primary_deep))
                                    }),
                            ),
                    );
                }
                format_and_style_row = format_and_style_row.child(
                    div().absolute().top_full().left_0().mt(px(4.)).child(
                        deferred(
                            anchored()
                                .anchor(Anchor::TopLeft)
                                .snap_to_window_with_margin(px(8.))
                                .child(menu),
                        )
                        .with_priority(1),
                    ),
                );
            } else if style_open {
                let active_style_norm = normalize_style_id(&cite_style);
                let style_panel = render_style_picker_panel(
                    "edge-cite",
                    &self.state,
                    &mut self.style_picker,
                    &active_style_norm,
                    true,
                    |this: &mut Self| &mut this.style_picker,
                    Self::on_quick_style_selected,
                    &theme,
                    cx,
                );
                let menu = div()
                    .id("edge-cite-style-dropdown-menu")
                    .debug_selector(|| "edge-cite-style-dropdown-menu".into())
                    .occlude()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .w(px(dropdown_w))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .shadow(theme.raised_shadow())
                    .p(px(8.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(style_panel);
                format_and_style_row = format_and_style_row.child(
                    div().absolute().top_full().left_0().mt(px(4.)).child(
                        deferred(
                            anchored()
                                .anchor(Anchor::TopLeft)
                                .snap_to_window_with_margin(px(8.))
                                .child(menu),
                        )
                        .with_priority(1),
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
                .pl(px(12.))
                .pr(px(10.))
                .py(px(10.))
                .gap(px(8.))
                .child(format_and_style_row)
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
                                .child(zn_ui_theme::tf(
                        zn_i18n::MsgId::ChromeCiteCopiedPreview,
                        &[("preview", zn_i18n::Arg::Text(&copied_preview))],
                    )),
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
                            .h(px(crate::grow(theme.scale, 24.)))
                            .pl(px(7.))
                            .pr(px(3.))
                            .rounded(px(theme.radius_sm))
                            .border_1()
                            .border_color(theme.primary_line)
                            .bg(theme.primary_soft)
                            .child(
                                div()
                                    .max_w(px(crate::grow(theme.scale, 180.)))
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

                let preview = self
                    .live_copied_text
                    .clone()
                    .or_else(|| self.live_preview(&cite_style, &latex_cmd));
                let count = self.cluster.len();
                let count_label = zn_ui_theme::tr_plural(
                    zn_i18n::MsgId::CiteClusterCount,
                    count as u64,
                    &[("count", zn_i18n::Arg::Int(count as i64))],
                );

                let cluster_header = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .w_full()
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(count_label)),
                    )
                    .child(
                        div()
                            .id("edge-cite-autocopied-badge")
                            .debug_selector(|| "edge-cite-autocopied-badge".into())
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .px(px(7.))
                            .py(px(2.))
                            .rounded_full()
                            .border_1()
                            .border_color(theme.primary_line)
                            .bg(theme.primary_soft)
                            .child(icon("check", 10.5, theme.primary_deep))
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.primary_deep)
                                    .whitespace_nowrap()
                                    .child(SharedString::from(zn_ui_state::platform_keys(
                                        &zn_ui_theme::tf(
                                            zn_i18n::MsgId::CiteCopiedPaste,
                                            &[("count", zn_i18n::Arg::Int(count as i64))],
                                        ),
                                    ))),
                            ),
                    );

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
                    .child(cluster_header)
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

                body = body.child(cluster_card);
            }

            // Scrollable item list with visible right-edge scrollbar thumb
            let mut list = div()
                .id("edge-cite-results")
                .occlude()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .gap(px(4.))
                .overflow_y_scroll()
                .track_scroll(&self.results_scroll)
                .pr(px(8.));

            if self.cached_matches.is_empty() {
                list = list.child(
                    div()
                        .px(px(10.))
                        .py(px(18.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(if query.trim().is_empty() {
                            zn_ui_theme::tr(zn_i18n::MsgId::CiteEmptyLibView)
                        } else {
                            zn_ui_theme::tr(zn_i18n::MsgId::CiteEmptyMatching)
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
                    let item_for_insert = item.clone();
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
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .id(("edge-cite-quick-insert", idx))
                                            .debug_selector(move || {
                                                format!("edge-cite-quick-insert-{idx}")
                                            })
                                            .tooltip(cite_settings_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChromeEdgeTipInsertDoc),
                                            ))
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap(px(3.))
                                            .h(px(crate::grow(theme.scale, 24.)))
                                            .px(px(7.))
                                            .rounded(px(theme.radius_sm))
                                            .border_1()
                                            .border_color(theme.primary_line)
                                            .bg(theme.primary_soft)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(primary_hover))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.insert_single_item(&item_for_insert, cx);
                                            }))
                                            .child(icon("check", 11.5, theme.primary_deep))
                                            .child(
                                                div()
                                                    .text_size(px(11. * theme.scale))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.primary_deep)
                                                    .whitespace_nowrap()
                                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteInsert)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id(("edge-cite-quick-copy", idx))
                                            .debug_selector(move || {
                                                format!("edge-cite-quick-copy-{idx}")
                                            })
                                            .tooltip(cite_settings_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteCopyCitationTip)))
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .size(px(24.))
                                            .rounded(px(theme.radius_sm))
                                            .border_1()
                                            .border_color(theme.border)
                                            .bg(theme.background)
                                            .cursor_pointer()
                                            .hover(move |s| {
                                                s.bg(quick_hover_bg)
                                                    .border_color(quick_hover_border)
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.copy_single_item(&item_for_copy, cx);
                                            }))
                                            .child(icon("copy", 12., theme.primary_deep)),
                                    ),
                            ),
                    );
                }
            }

            let mut list_wrap = div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(list);
            if let Some(thumb) = scroll_thumb_overlay(&self.results_scroll, &theme) {
                list_wrap = list_wrap.child(thumb);
            }
            body = body.child(list_wrap);

            let has_copy_target = !self.cluster.is_empty() || !self.cached_matches.is_empty();
            let footer_hint = if !self.cluster.is_empty() {
                zn_ui_state::platform_keys(&zn_ui_theme::tf(
                    zn_i18n::MsgId::CiteSelectedConfirm,
                    &[("count", zn_i18n::Arg::Int(self.cluster.len() as i64))],
                ))
            } else if let Some(top) = self.cached_matches.first() {
                let top_t = truncate_chars(&top.title, 24);
                zn_ui_theme::tf(
                    zn_i18n::MsgId::CiteTopMatch,
                    &[("title", zn_i18n::Arg::Text(&top_t))],
                )
                .to_string()
            } else {
                zn_ui_theme::tr(zn_i18n::MsgId::CiteTypeToSearch).to_string()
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
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            button(
                                "edge-cite-copy-btn",
                                zn_ui_theme::tr(zn_i18n::MsgId::CommonCopy),
                                Some("copy"),
                                ButtonVariant::Outline,
                                28.,
                                &theme,
                            )
                            .debug_selector(|| "edge-cite-copy-btn".into())
                            .when(!has_copy_target, |d| d.opacity(0.55))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copy_cluster_or_top_match(cx);
                            })),
                        )
                        .child(
                            button(
                                "edge-cite-insert-btn",
                                zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteInsert),
                                Some("check"),
                                if has_copy_target {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Outline
                                },
                                28.,
                                &theme,
                            )
                            .debug_selector(|| "edge-cite-insert-btn".into())
                            .when(!has_copy_target, |d| d.opacity(0.55))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.insert_cluster_or_top_match(cx);
                            })),
                        ),
                );

            let panel = root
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
                            "6" => Some(5),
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
                .child(resize_handle);
            wrap_panel(panel.into_any_element())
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
    fn right_edge_drag_does_not_accumulate_pending_resizes() {
        let mut drag = SidebarDrag::start(380., 380., 2.);
        for _ in 0..5 {
            drag.width = drag.width_at(380., -40.);
            assert_eq!(drag.width, 422.);
        }
        // Same pointer after a configure moves the left edge under the grab.
        assert_eq!(drag.width_at(422., 2.), 422.);
        for _ in 0..5 {
            drag.width = drag.width_at(422., 50.);
            assert_eq!(drag.width, 374.);
        }
    }

    #[test]
    fn transparent_gutter_tracks_small_moves_reversals_and_both_limits() {
        let drag = SidebarDrag::start(720., 380., 342.5);
        for (x, width) in [
            (342.5, 380.),
            (341.5, 381.),
            (300.5, 422.),
            (360.5, 362.),
            (-40., 720.),
            (500., 320.),
            (342.5, 380.),
        ] {
            assert_eq!(drag.width_at(720., x), width);
        }
    }

    #[test]
    fn width_button_cycles_from_the_panel_width() {
        assert_eq!(next_sidebar_width(380.), 480.);
        assert_eq!(next_sidebar_width(480.), 620.);
        assert_eq!(next_sidebar_width(620.), 380.);
    }

    #[test]
    fn edge_cite_constants_match_contract() {
        assert_eq!(EDGE_CITE_HANDLE_W, 22.0);
        assert_eq!(EDGE_CITE_HANDLE_H, 96.0);
        assert_eq!(EDGE_CITE_SIDEBAR_W, 380.0);
        assert_eq!(EDGE_CITE_SIDEBAR_MIN_W, 320.0);
        assert_eq!(EDGE_CITE_SIDEBAR_MAX_W, 720.0);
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
