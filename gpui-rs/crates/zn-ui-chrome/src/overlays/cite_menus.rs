//! The Format and Style menus of the Citation Manager, shared by its window
//! ([`super::integration_dialog::IntegrationDialogView`]) and its sidebar
//! ([`super::edge_cite_sidebar::EdgeCiteSidebarView`]). The style list is also part of their
//! settings panel.

use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, AnyView, App, AppContext, AsyncApp, Context, Div, Entity, FocusHandle,
    Focusable, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, Render, Role, ScrollHandle, SharedString, Stateful, StatefulInteractiveElement,
    Styled, WeakEntity, Window, anchored, deferred, div, point, px,
};
use zn_i18n::{Arg, MsgId};
use zn_ui_state::{
    AppState, RECENT_CITE_STYLES, RepoStyleEntry, StyleCatalogEntry, ToastKind,
    UniversalCiteFormat, download_and_install_repo_style, fetch_or_load_repo_index,
    search_repo_styles, search_styles, universal_cite_format_label,
};
use zn_ui_theme::{
    DirExt, LogicalStyled, TextInputEvent, ThemeTokens, ZnTextInput, focus_ring_shadows, icon,
    scroll_thumb_overlay, tf, tr, with_alpha,
};

use super::integration_dialog::{alt_key_name, normalize_style_id, truncate_chars};
use crate::grow;

/// How many styles of the online list are shown at a time; typing finds the others.
const MAX_ONLINE_STYLES: usize = 40;

/// A view that shows the two menus.
pub(super) trait CiteMenuHost: Sized + 'static {
    /// Start of the element ids.
    const PREFIX: &'static str;
    fn app_state(&self) -> &Entity<AppState>;
    fn menus(&mut self) -> &mut CiteMenus;
    fn cite_format(&self) -> UniversalCiteFormat;
    fn choose_format(&mut self, format: UniversalCiteFormat, cx: &mut Context<Self>);
    /// Write the chosen items again in the new style.
    fn cite_style_changed(&mut self, cx: &mut Context<Self>);
    /// Put the cursor back into the box that searches the library.
    fn focus_library_search(&mut self, cx: &mut Context<Self>);
    fn handle_escape(&mut self, cx: &mut Context<Self>);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CiteMenu {
    Format,
    Style,
}

/// Loading state of the list of styles in the Zotero Style Repository.
enum OnlineStyles {
    Idle,
    Loading,
    Loaded(Vec<RepoStyleEntry>),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StyleSection {
    Recent,
    Installed,
    Online,
}

#[derive(Debug, Clone)]
struct StyleRow {
    section: StyleSection,
    id: String,
    name: SharedString,
    /// `"author-date"`, `"numeric"`, `"note"`, …
    category: String,
}

/// What the rows were made for: the search, whether the online list is shown, the style in use
/// and the ones before it.
type RowsKey = (String, bool, String, Vec<String>);

/// State of the two menus and of the style list in them.
pub(super) struct CiteMenus {
    open: Option<CiteMenu>,
    style_search_input: Entity<ZnTextInput>,
    needs_style_focus: bool,
    scroll: ScrollHandle,
    online: OnlineStyles,
    /// Show the styles that can be downloaded instead of the installed ones.
    show_online: bool,
    installing: Option<String>,
    rows: Vec<StyleRow>,
    rows_key: Option<RowsKey>,
    /// Row that Enter takes.
    highlight: usize,
    /// Name of the style in use, by its id.
    current: (String, SharedString),
}

impl CiteMenus {
    pub(super) fn new<V: CiteMenuHost>(cx: &mut Context<V>) -> Self {
        let style_search_input = cx.new(|cx| {
            ZnTextInput::new(tr(MsgId::CiteMenuSearchStyles), cx)
                .with_bordered()
                .with_font_size(12.)
        });
        cx.subscribe(
            &style_search_input,
            |this: &mut V, _, event: &TextInputEvent, cx| {
                zn_ui_theme::hot_call(|| match event {
                    TextInputEvent::Changed(_) => cx.notify(),
                    TextInputEvent::Submit(_) => {
                        let highlight = this.menus().highlight;
                        choose_row(this, highlight, cx);
                    }
                    TextInputEvent::Cancel => this.handle_escape(cx),
                });
            },
        )
        .detach();
        Self {
            open: None,
            style_search_input,
            needs_style_focus: false,
            scroll: ScrollHandle::new(),
            online: OnlineStyles::Idle,
            show_online: false,
            installing: None,
            rows: Vec::new(),
            rows_key: None,
            highlight: 0,
            current: Default::default(),
        }
    }

    pub(super) fn is_open(&self, menu: CiteMenu) -> bool {
        self.open == Some(menu)
    }

    /// Close the open menu. Says whether there was one.
    pub(super) fn close(&mut self) -> bool {
        self.needs_style_focus = false;
        self.open.take().is_some()
    }

    pub(super) fn style_focus_handle(&self, cx: &App) -> FocusHandle {
        self.style_search_input.read(cx).focus_handle(cx)
    }

    /// The search box of the style menu, when it was just opened and needs the cursor.
    pub(super) fn take_style_focus(&mut self, cx: &App) -> Option<FocusHandle> {
        std::mem::take(&mut self.needs_style_focus).then(|| self.style_focus_handle(cx))
    }

    pub(super) fn set_style_query(&self, query: &str, cx: &mut App) {
        self.style_search_input
            .update(cx, |input, cx| input.set_text(query.to_owned(), cx));
    }

    /// Name of the style `id` for the closed menu.
    fn current_name(&mut self, id: &str) -> SharedString {
        if self.current.1.is_empty() || self.current.0 != id {
            self.current = (
                id.to_owned(),
                installed_style(&search_styles("", None), id).1,
            );
        }
        self.current.1.clone()
    }

    fn refresh_rows(&mut self, style: &str, recent: &[String], cx: &App) {
        let query = self.style_search_input.read(cx).text().trim().to_owned();
        let key = (query, self.show_online, style.to_owned(), recent.to_vec());
        if self.rows_key.as_ref() == Some(&key) {
            return;
        }
        let same_list = self
            .rows_key
            .as_ref()
            .is_some_and(|old| old.0 == key.0 && old.1 == key.1);
        if !same_list {
            self.highlight = 0;
            self.scroll.scroll_to_item(0);
        }
        let online = match &self.online {
            OnlineStyles::Loaded(entries) => entries.as_slice(),
            _ => &[],
        };
        self.rows = style_rows(&key.0, self.show_online, style, recent, online);
        self.rows_key = Some(key);
    }

    /// Move the highlight by one row and keep it in view.
    fn move_highlight(&mut self, down: bool) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        self.highlight = if down {
            (self.highlight + 1).min(last)
        } else {
            self.highlight.saturating_sub(1)
        };
        // The headings are children of the list too.
        let headings = self.rows[..=self.highlight]
            .chunk_by(|a, b| a.section == b.section)
            .count();
        self.scroll.scroll_to_item(self.highlight + headings);
    }
}

/// The installed style `id` among `styles`: its own id and its name. A style that is not installed
/// (any more) goes by its id.
fn installed_style(styles: &[StyleCatalogEntry], id: &str) -> (String, SharedString) {
    styles
        .iter()
        .find(|s| s.id.eq_ignore_ascii_case(id))
        .map_or_else(
            || (id.to_owned(), id.to_owned().into()),
            |s| (s.id.clone(), style_name(&s.id, &s.title)),
        )
}

/// The name of a style as people say it. The official titles of the best-known styles name the
/// book that describes them, such as "NLM/Vancouver: Citing Medicine 2nd edition
/// (citation-sequence)".
fn style_name(id: &str, title: &str) -> SharedString {
    match id {
        "vancouver" => return "Vancouver".into(),
        "ieee" => return "IEEE".into(),
        "harvard-cite-them-right" => {
            let book = title.split(" (").next().unwrap_or(title);
            return format!("Harvard ({book})").into();
        }
        _ => {}
    }
    title
        .replacen("APA Style ", "APA ", 1)
        .replacen(" Manual of Style ", " ", 1)
        .replacen("MLA Handbook ", "MLA ", 1)
        .into()
}

fn style_rows(
    query: &str,
    show_online: bool,
    style: &str,
    recent: &[String],
    online: &[RepoStyleEntry],
) -> Vec<StyleRow> {
    let mut rows: Vec<StyleRow> = Vec::new();
    let installed = search_styles(query, None);
    if !show_online {
        let row = |section, entry: &StyleCatalogEntry| StyleRow {
            section,
            id: entry.id.clone(),
            name: style_name(&entry.id, &entry.title),
            category: entry.category.clone(),
        };
        if query.is_empty() {
            let mut used: Vec<&str> = vec![style];
            used.extend(recent.iter().map(String::as_str).filter(|id| *id != style));
            rows.extend(
                used.iter()
                    .filter_map(|id| installed.iter().find(|s| s.id.eq_ignore_ascii_case(id)))
                    .take(RECENT_CITE_STYLES)
                    .map(|entry| row(StyleSection::Recent, entry)),
            );
        }
        let recent_rows = rows.len();
        rows.extend(
            installed
                .iter()
                .map(|entry| row(StyleSection::Installed, entry)),
        );
        // "Vancouver" before the other styles that have it in their name.
        let typed = query.to_lowercase();
        rows[recent_rows..].sort_by_cached_key(|r| {
            let name = r.name.to_lowercase();
            (!name.starts_with(&typed), name)
        });
    }
    if show_online || !query.is_empty() {
        let have: HashSet<String> = installed
            .iter()
            .map(|s| s.id.to_ascii_lowercase())
            .collect();
        rows.extend(
            search_repo_styles(online, query, None, MAX_ONLINE_STYLES)
                .into_iter()
                .filter(|s| !s.installed && !have.contains(&s.id.to_ascii_lowercase()))
                .map(|s| StyleRow {
                    section: StyleSection::Online,
                    name: s.title.into(),
                    id: s.id,
                    category: s.format,
                }),
        );
    }
    rows
}

/// How a style cites: "Author, year", "Number", …
fn style_kind(category: &str) -> SharedString {
    tr(match category {
        "numeric" => MsgId::CiteMenuKindNumber,
        "note" => MsgId::CiteMenuKindFootnote,
        "author" => MsgId::ItemPaneAuthor,
        "label" => MsgId::CiteStyleFormatLabel,
        _ => MsgId::CiteMenuKindAuthorYear,
    })
}

fn format_hint(format: UniversalCiteFormat) -> SharedString {
    match format {
        UniversalCiteFormat::PlainText => tr(MsgId::CiteFmtPlainDesc),
        UniversalCiteFormat::Formatted => tr(MsgId::CiteFmtFormattedDesc),
        UniversalCiteFormat::Bibliography => tr(MsgId::CiteFmtBibDesc),
        UniversalCiteFormat::Latex => "\\cite{smith2023}".into(),
        UniversalCiteFormat::Pandoc => "[@smith2023]".into(),
        UniversalCiteFormat::Scannable => "{Smith, 2023 #smith2023}".into(),
        UniversalCiteFormat::CitationKey => "smith2023,patel2023".into(),
    }
}

pub(super) fn toggle_menu<V: CiteMenuHost>(this: &mut V, menu: CiteMenu, cx: &mut Context<V>) {
    if menu == CiteMenu::Style && !this.cite_format().uses_style() {
        return;
    }
    let menus = this.menus();
    let opens = menus.open != Some(menu);
    menus.close();
    if opens {
        menus.open = Some(menu);
        if menu == CiteMenu::Style {
            menus.needs_style_focus = true;
            menus.show_online = false;
            menus.rows_key = None;
            menus.set_style_query("", cx);
            load_cached_online_styles(this, cx);
        }
    } else {
        this.focus_library_search(cx);
    }
    cx.notify();
}

/// The keys both views know: Alt+1 to Alt+6 and Tab for the format, Alt+S for the style menu, and
/// the arrows in it. Says whether `ev` was one of them.
pub(super) fn handle_menu_key<V: CiteMenuHost>(
    this: &mut V,
    ev: &KeyDownEvent,
    cx: &mut Context<V>,
) -> bool {
    let key = ev.keystroke.key.as_str();
    let mods = ev.keystroke.modifiers;
    if mods.control || mods.platform {
        return false;
    }
    if mods.alt {
        if key == "s" {
            toggle_menu(this, CiteMenu::Style, cx);
            return true;
        }
        let format = key
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(UniversalCiteFormat::from_index);
        if let Some(format) = format {
            pick_format(this, format, cx);
        }
        return format.is_some();
    }
    let in_styles = this.menus().is_open(CiteMenu::Style);
    match key {
        "up" | "down" if in_styles => {
            this.menus().move_highlight(key == "down");
            cx.notify();
        }
        "tab" if in_styles => {
            this.menus().move_highlight(!mods.shift);
            cx.notify();
        }
        "tab" => {
            let format = this.cite_format();
            let next = if mods.shift {
                format.prev()
            } else {
                format.next()
            };
            pick_format(this, next, cx);
        }
        _ => return false,
    }
    true
}

fn pick_format<V: CiteMenuHost>(this: &mut V, format: UniversalCiteFormat, cx: &mut Context<V>) {
    if this.menus().close() {
        this.focus_library_search(cx);
    }
    this.choose_format(format, cx);
    cx.notify();
}

fn choose_row<V: CiteMenuHost>(this: &mut V, index: usize, cx: &mut Context<V>) {
    let Some(row) = this.menus().rows.get(index).cloned() else {
        return;
    };
    if row.section == StyleSection::Online {
        install_style(this, row, cx);
    } else {
        choose_style(this, row.id, cx);
    }
}

fn choose_style<V: CiteMenuHost>(this: &mut V, id: String, cx: &mut Context<V>) {
    this.app_state()
        .clone()
        .update(cx, |st, cx| st.set_cite_style(id, cx));
    if this.menus().close() {
        this.focus_library_search(cx);
    }
    this.cite_style_changed(cx);
    cx.notify();
}

fn install_style<V: CiteMenuHost>(this: &mut V, row: StyleRow, cx: &mut Context<V>) {
    let menus = this.menus();
    if menus.installing.is_some() {
        return;
    }
    menus.installing = Some(row.id.clone());
    cx.notify();

    let id = row.id.clone();
    let download = cx
        .background_executor()
        .spawn(async move { download_and_install_repo_style(&id) });
    cx.spawn(async move |this: WeakEntity<V>, cx: &mut AsyncApp| {
        let result = download.await;
        let _ = this.update(cx, |this, cx| {
            this.menus().installing = None;
            let state = this.app_state().clone();
            match result {
                Ok(installed) => {
                    let menus = this.menus();
                    if let OnlineStyles::Loaded(entries) = &mut menus.online {
                        for entry in entries {
                            entry.installed |= entry.id.eq_ignore_ascii_case(&row.id)
                                || entry.id.eq_ignore_ascii_case(&installed.id);
                        }
                    }
                    menus.rows_key = None;
                    menus.show_online = false;
                    state.update(cx, |st, cx| {
                        st.toast(
                            tf(
                                MsgId::CiteToastInstalledStyle,
                                &[("title", Arg::Text(&installed.title))],
                            ),
                            Some(tr(MsgId::CiteToastInstalledStyleDesc).to_string()),
                            ToastKind::Success,
                            cx,
                        );
                    });
                    choose_style(this, installed.id, cx);
                }
                Err(err) => state.update(cx, |st, cx| {
                    st.toast(
                        tf(
                            MsgId::CiteToastInstallStyleErr,
                            &[("title", Arg::Text(&row.name))],
                        ),
                        Some(err),
                        ToastKind::Error,
                        cx,
                    );
                }),
            }
            cx.notify();
        });
    })
    .detach();
}

/// Have the online styles at hand for the search when that needs no download.
pub(super) fn load_cached_online_styles<V: CiteMenuHost>(this: &mut V, cx: &mut Context<V>) {
    if !matches!(this.menus().online, OnlineStyles::Idle) {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let cached = zn_ui_state::styles_index_cache_path().is_file();
    #[cfg(target_arch = "wasm32")]
    let cached = true;
    if cached {
        load_online_styles(this, false, cx);
    }
}

fn load_online_styles<V: CiteMenuHost>(this: &mut V, again: bool, cx: &mut Context<V>) {
    if matches!(this.menus().online, OnlineStyles::Loading) {
        return;
    }
    this.menus().online = OnlineStyles::Loading;
    cx.notify();
    let load = cx
        .background_executor()
        .spawn(async move { fetch_or_load_repo_index(again) });
    cx.spawn(async move |this: WeakEntity<V>, cx: &mut AsyncApp| {
        let result = load.await;
        let _ = this.update(cx, |this, cx| {
            let menus = this.menus();
            menus.online = match result {
                Ok(entries) => OnlineStyles::Loaded(entries),
                Err(err) => OnlineStyles::Error(err),
            };
            menus.rows_key = None;
            cx.notify();
        });
    })
    .detach();
}

struct CiteTooltip(SharedString);

impl Render for CiteTooltip {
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

pub(super) fn cite_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| cx.new(|_| CiteTooltip(text.clone())).into()
}

/// A closed menu: what it is for, what is chosen, and an arrow.
fn menu_button(
    id: &'static str,
    label: Option<SharedString>,
    value: SharedString,
    open: bool,
    enabled: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover = with_alpha(theme.primary, 0.08);
    let ring = focus_ring_shadows(theme);
    let value_color = if open {
        theme.primary_deep
    } else if enabled {
        theme.foreground
    } else {
        theme.muted_foreground
    };
    let arrow_color = if open {
        theme.primary_deep
    } else {
        theme.muted_foreground
    };
    div()
        .id(id)
        .debug_selector(move || id.into())
        .role(Role::Button)
        .flex_row_dir(theme.dir)
        .min_w_0()
        .items_center()
        .gap(px(7.))
        .h(px(grow(theme.scale, 30.)))
        .px(px(9.))
        .rounded(px(theme.radius_md))
        .border_1()
        .when(open, |d| {
            d.bg(theme.primary_soft).border_color(theme.primary_line)
        })
        .when(!open && enabled, |d| {
            d.bg(theme.card_surface_bg())
                .border_color(theme.border)
                .hover(move |s| s.bg(hover))
        })
        .when(!enabled, |d| d.border_dashed().border_color(theme.input))
        .when(enabled, |d| {
            d.tab_index(0)
                .cursor_pointer()
                .focus_visible(move |s| s.shadow(ring))
        })
        .text_size(px(12. * theme.scale))
        .when_some(label, |d, label| {
            d.child(
                div()
                    .flex_none()
                    .text_color(theme.muted_foreground)
                    .child(label),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_start(theme.dir)
                .when(enabled, |d| d.font_weight(FontWeight::MEDIUM))
                .text_color(value_color)
                .child(value),
        )
        .when(enabled, |d| {
            d.child(icon(
                if open { "chevron-up" } else { "chevron-down" },
                12.,
                arrow_color,
            ))
        })
}

/// The line with the two menus, `row_w` wide, with the open one below it.
pub(super) fn render_menu_row<V: CiteMenuHost>(
    this: &mut V,
    row_w: f32,
    theme: &ThemeTokens,
    window: &Window,
    cx: &mut Context<V>,
) -> AnyElement {
    let format = this.cite_format();
    let alt = alt_key_name();
    let (style, app) = {
        let st = this.app_state().read(cx);
        (
            normalize_style_id(&st.cite_style),
            st.universal_picker_app_name().map(str::to_owned),
        )
    };
    let format_open = this.menus().is_open(CiteMenu::Format);
    let style_open = this.menus().is_open(CiteMenu::Style);
    // The sidebar has no room for both labels; the formats speak for themselves.
    let wide = row_w >= grow(theme.scale, 460.);
    let format_w = grow(theme.scale, if wide { 212. } else { 128. });

    let format_tip = match &app {
        Some(app) => tf(
            MsgId::CiteMenuFormatTipForApp,
            &[("app", Arg::Text(app)), ("alt", Arg::Ltr(alt))],
        ),
        None => tf(MsgId::CiteMenuFormatTip, &[("alt", Arg::Ltr(alt))]),
    };
    let (format_id, style_id) = menu_button_ids(V::PREFIX);
    let format_btn = menu_button(
        format_id,
        wide.then(|| tr(MsgId::CiteMenuFormat)),
        universal_cite_format_label(format).to_string().into(),
        format_open,
        true,
        theme,
    )
    .flex_none()
    .w(px(format_w))
    .tooltip(cite_tooltip(format_tip))
    .on_click(cx.listener(|this, _, _, cx| toggle_menu(this, CiteMenu::Format, cx)));

    let uses_style = format.uses_style();
    let style_value = if uses_style {
        this.menus().current_name(&style)
    } else {
        let format = universal_cite_format_label(format).to_string();
        tf(
            MsgId::CiteMenuStyleNotNeeded,
            &[("format", Arg::Text(&format))],
        )
    };
    let style_btn = menu_button(
        style_id,
        Some(tr(MsgId::CiteMenuStyle)),
        style_value,
        style_open,
        uses_style,
        theme,
    )
    .flex_1()
    .tooltip(cite_tooltip(if uses_style {
        tf(MsgId::CiteMenuStyleTip, &[("alt", Arg::Ltr(alt))])
    } else {
        tr(MsgId::CiteMenuStyleNotNeededTip)
    }))
    .when(uses_style, |d| {
        d.on_click(cx.listener(|this, _, _, cx| toggle_menu(this, CiteMenu::Style, cx)))
    });

    let row = div()
        .relative()
        .flex_none()
        .w_full()
        .flex_row_dir(theme.dir)
        .items_center()
        .gap(px(8.))
        .child(format_btn)
        .child(style_btn);
    let (menu, at_end) = if format_open {
        let width = grow(theme.scale, 300.).min(row_w);
        (render_format_menu(format, width, theme, cx), false)
    } else if style_open {
        let width = if wide { row_w - format_w - 8. } else { row_w };
        (render_style_menu(this, width, theme, window, cx), true)
    } else {
        return row.into_any_element();
    };

    let right = at_end != (theme.dir.is_rtl());
    let size = window.viewport_size();
    row
        // A click anywhere else, also on the button of the menu, closes it.
        .child(
            deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("cite-menu-backdrop")
                        .occlude()
                        .w(size.width)
                        .h(size.height)
                        .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.menus().close();
                            this.focus_library_search(cx);
                            cx.notify();
                        })),
                ),
            )
            .with_priority(1),
        )
        .child(
            div()
                .absolute()
                .top_full()
                .mt(px(4.))
                .when(right, |d| d.right_0())
                .when(!right, |d| d.left_0())
                .child(
                    deferred(
                        anchored()
                            .anchor(if right {
                                Anchor::TopRight
                            } else {
                                Anchor::TopLeft
                            })
                            .snap_to_window_with_margin(px(8.))
                            .child(menu),
                    )
                    .with_priority(2),
                ),
        )
        .into_any_element()
}

/// Ids of the two buttons. Element ids of GPUI's debug selectors want `'static` text.
fn menu_button_ids(prefix: &str) -> (&'static str, &'static str) {
    if prefix == "edge-cite" {
        (
            "edge-cite-format-dropdown-btn",
            "edge-cite-active-style-btn",
        )
    } else {
        (
            "cite-picker-format-dropdown-btn",
            "cite-picker-active-style-btn",
        )
    }
}

fn menu_panel(id: String, width: f32, theme: &ThemeTokens) -> Stateful<Div> {
    let selector = id.clone();
    div()
        .id(SharedString::from(id))
        .debug_selector(move || selector.clone())
        .role(Role::Menu)
        .occlude()
        .flex()
        .flex_col()
        .w(px(width))
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .text_color(theme.popover_foreground)
        .shadow(theme.raised_shadow())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn render_format_menu<V: CiteMenuHost>(
    active: UniversalCiteFormat,
    width: f32,
    theme: &ThemeTokens,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let hover = with_alpha(theme.primary, 0.08);
    let mut menu =
        menu_panel(format!("{}-format-dropdown-menu", V::PREFIX), width, theme).p(px(4.));
    for (idx, format) in UniversalCiteFormat::ALL.into_iter().enumerate() {
        let chosen = format == active;
        let keys = format!("{}+{}", alt_key_name(), format.shortcut_digit());
        menu = menu.child(
            div()
                .id(("cite-format", idx))
                .debug_selector(move || format!("{}-fmt-{idx}", V::PREFIX))
                .role(Role::MenuItem)
                .flex_row_dir(theme.dir)
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                .py(px(5.))
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .when(chosen, |d| d.bg(theme.primary_soft))
                .when(!chosen, |d| d.hover(move |s| s.bg(hover)))
                .on_click(cx.listener(move |this, _, _, cx| pick_format(this, format, cx)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .text_start(theme.dir)
                        .whitespace_nowrap()
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .when(chosen, |d| {
                                    d.font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.primary_deep)
                                })
                                .child(universal_cite_format_label(format).to_string()),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(px(10.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(format_hint(format)),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(keys),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(13.))
                        .when(chosen, |d| d.child(icon("check", 13., theme.primary_deep))),
                ),
        );
    }
    menu
}

fn render_style_menu<V: CiteMenuHost>(
    this: &mut V,
    width: f32,
    theme: &ThemeTokens,
    window: &Window,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    // All of the menu but its list, and what is above it in the window.
    let list_h = f32::from(window.viewport_size().height) - grow(theme.scale, 275.);
    let list_h = list_h.clamp(grow(theme.scale, 90.), grow(theme.scale, 330.));
    menu_panel(format!("{}-style-dropdown-menu", V::PREFIX), width, theme)
        .p(px(6.))
        .child(render_style_list(this, list_h, theme, cx))
        .child(menu_line(theme))
        .child(
            div()
                .px(px(8.))
                .pt(px(4.))
                .pb(px(3.))
                .text_start(theme.dir)
                .text_size(px(11. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(tr(MsgId::CiteMenuStyleScope)),
        )
}

fn menu_line(theme: &ThemeTokens) -> Div {
    div()
        .flex_none()
        .h(px(1.))
        .w_full()
        .my(px(4.))
        .bg(theme.border)
}

/// The styles with their search box: the ones used last, all installed ones, and the ones that
/// can be downloaded. At most `list_h` of the rows are in view.
pub(super) fn render_style_list<V: CiteMenuHost>(
    this: &mut V,
    list_h: f32,
    theme: &ThemeTokens,
    cx: &mut Context<V>,
) -> Div {
    let (style, recent) = {
        let st = this.app_state().read(cx);
        (
            normalize_style_id(&st.cite_style),
            st.recent_cite_styles.clone(),
        )
    };
    let menus = this.menus();
    menus.refresh_rows(&style, &recent, cx);
    let (rows, highlight) = (menus.rows.clone(), menus.highlight);
    let installing = menus.installing.clone();
    let (search, scroll) = (menus.style_search_input.clone(), menus.scroll.clone());
    let show_online = menus.show_online;
    let searching = menus.rows_key.as_ref().is_some_and(|key| !key.0.is_empty());

    let mut list = div()
        .id(format!("{}-style-list", V::PREFIX))
        .debug_selector(|| format!("{}-style-list", V::PREFIX))
        .flex()
        .flex_col()
        .w_full()
        .max_h(px(list_h))
        .overflow_y_scroll()
        .track_scroll(&scroll);
    let mut section = None;
    for (idx, row) in rows.iter().enumerate() {
        if section != Some(row.section) {
            section = Some(row.section);
            let count = rows.iter().filter(|r| r.section == row.section).count();
            list = list.child(section_heading(row.section, count, searching, theme));
        }
        let chosen = row.section != StyleSection::Online && row.id.eq_ignore_ascii_case(&style);
        let busy = installing.as_deref() == Some(row.id.as_str());
        list = list.child(
            style_row::<V>(idx, row, chosen, idx == highlight, busy, theme)
                .on_click(cx.listener(move |this, _, _, cx| choose_row(this, idx, cx))),
        );
    }
    let note = |text: SharedString| {
        div()
            .flex_none()
            .px(px(8.))
            .py(px(8.))
            .text_start(theme.dir)
            .text_size(px(11.5 * theme.scale))
            .text_color(theme.muted_foreground)
            .child(text)
    };
    match &this.menus().online {
        OnlineStyles::Loading if show_online => {
            list = list.child(note(tr(MsgId::ChromeCiteLoadingRepo)));
        }
        OnlineStyles::Error(err) if show_online => {
            let err = truncate_chars(err, 90);
            list = list
                .child(note(tf(
                    MsgId::CiteRepoOffline,
                    &[("err", Arg::Text(&err))],
                )))
                .child(
                    link_row(
                        format!("{}-repo-retry-btn", V::PREFIX),
                        "refresh-cw",
                        tr(MsgId::ChromeCiteRetry),
                        None,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| load_online_styles(this, true, cx))),
                );
        }
        _ if rows.is_empty() => {
            list = list.child(note(tr(MsgId::ChromeCiteNoMatchingStyles)));
        }
        _ => {}
    }

    let more = if show_online {
        link_row(
            format!("{}-browse-repo-btn", V::PREFIX),
            theme.dir.directional_icon("arrow-left"),
            tr(MsgId::CiteMenuBackToInstalled),
            None,
            theme,
        )
    } else {
        link_row(
            format!("{}-browse-repo-btn", V::PREFIX),
            "globe",
            tr(MsgId::CiteMenuMoreStyles),
            Some(tr(MsgId::CiteMenuMoreStylesCount)),
            theme,
        )
    }
    .on_click(cx.listener(|this, _, window, cx| {
        let menus = this.menus();
        menus.show_online = !menus.show_online;
        let load = menus.show_online
            && matches!(menus.online, OnlineStyles::Idle | OnlineStyles::Error(_));
        // The search goes on in the other list.
        let search = menus.style_focus_handle(cx);
        window.focus(&search, cx);
        if load {
            load_online_styles(this, false, cx);
        }
        cx.notify();
    }));

    div()
        .flex()
        .flex_col()
        .w_full()
        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
            // In the settings panel the list is not a menu; here the arrows work in both.
            let key = ev.keystroke.key.as_str();
            if matches!(key, "up" | "down") && !ev.keystroke.modifiers.modified() {
                this.menus().move_highlight(key == "down");
                cx.stop_propagation();
                cx.notify();
            }
        }))
        .child(
            div()
                .debug_selector(|| format!("{}-style-search", V::PREFIX))
                .flex_none()
                .flex_row_dir(theme.dir)
                .items_center()
                .gap(px(6.))
                .px(px(2.))
                .child(icon("search", 13., theme.muted_foreground))
                .child(div().flex_1().min_w_0().child(search)),
        )
        .child(
            div()
                .relative()
                .w_full()
                .child(list)
                .when_some(scroll_thumb_overlay(&scroll, theme), |d, thumb| {
                    d.child(thumb)
                }),
        )
        .child(menu_line(theme))
        .child(more)
}

fn section_heading(
    section: StyleSection,
    count: usize,
    searching: bool,
    theme: &ThemeTokens,
) -> Div {
    let text = match section {
        StyleSection::Recent => tr(MsgId::CiteMenuRecentStyles),
        StyleSection::Installed if searching => tr(MsgId::CiteMenuFoundStyles),
        StyleSection::Installed => tf(
            MsgId::CiteMenuInstalledStyles,
            &[("count", Arg::Int(count as i64))],
        ),
        StyleSection::Online => tr(MsgId::CiteRepoHeading),
    };
    div()
        .flex_none()
        .px(px(8.))
        .pt(px(8.))
        .pb(px(4.))
        .text_start(theme.dir)
        .text_size(px(11. * theme.scale))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted_foreground)
        .child(text)
}

fn style_row<V: CiteMenuHost>(
    idx: usize,
    row: &StyleRow,
    chosen: bool,
    highlighted: bool,
    busy: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover = with_alpha(theme.foreground, 0.06);
    let kind = match row.section {
        StyleSection::Recent => "recent",
        StyleSection::Installed => "installed",
        StyleSection::Online => "repo",
    };
    let selector = format!("{}-{kind}-style-{}", V::PREFIX, row.id);
    let online = row.section == StyleSection::Online;
    div()
        .id(("cite-style", idx))
        .debug_selector(move || selector.clone())
        .role(Role::MenuItem)
        .aria_label(row.name.clone())
        .aria_selected(highlighted)
        .flex_none()
        .flex_row_dir(theme.dir)
        .items_center()
        .gap(px(8.))
        .h(px(grow(theme.scale, 28.)))
        .ps(theme.dir, px(8.))
        // Room for the scrollbar.
        .pe(theme.dir, px(12.))
        .rounded(px(theme.radius_sm))
        .cursor_pointer()
        .when(chosen, |d| d.bg(theme.primary_soft))
        .when(highlighted && !chosen, |d| d.bg(hover))
        .hover(move |s| s.bg(hover))
        .child(
            div()
                .flex_none()
                .w(px(13.))
                .when(chosen, |d| d.child(icon("check", 13., theme.primary_deep))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_start(theme.dir)
                .text_size(px(12.5 * theme.scale))
                .when(chosen, |d| {
                    d.font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.primary_deep)
                })
                .child(row.name.clone()),
        )
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_size(px(11. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(if busy {
                    tr(MsgId::FirstRunInstallingEllipsis)
                } else {
                    style_kind(&row.category)
                }),
        )
        .when(online, |d| {
            d.child(icon(
                if busy { "loader" } else { "download" },
                12.,
                theme.primary_deep,
            ))
        })
}

/// A row that does something else than choose a style.
fn link_row(
    id: String,
    icon_name: &str,
    label: SharedString,
    hint: Option<SharedString>,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover = with_alpha(theme.foreground, 0.06);
    let selector = id.clone();
    div()
        .id(SharedString::from(id))
        .debug_selector(move || selector.clone())
        .role(Role::MenuItem)
        .flex_none()
        .flex_row_dir(theme.dir)
        .items_center()
        .gap(px(8.))
        .h(px(grow(theme.scale, 28.)))
        .ps(theme.dir, px(8.))
        .pe(theme.dir, px(12.))
        .rounded(px(theme.radius_sm))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(icon(icon_name, 13., theme.muted_foreground))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .text_start(theme.dir)
                .text_size(px(12.5 * theme.scale))
                .child(label),
        )
        .when_some(hint, |d, hint| {
            d.child(
                div()
                    .flex_none()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(hint),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn best_known_styles_go_by_the_name_people_use() {
        let names: Vec<(String, SharedString)> = search_styles("", None)
            .into_iter()
            .map(|s| (s.id.clone(), style_name(&s.id, &s.title)))
            .collect();
        let name = |id: &str| names.iter().find(|(i, _)| i == id).unwrap().1.to_string();
        assert!(
            name("apa").starts_with("APA ") && !name("apa").contains("Style"),
            "{}",
            name("apa")
        );
        assert_eq!(name("vancouver"), "Vancouver");
        assert_eq!(name("ieee"), "IEEE");
        assert!(name("harvard-cite-them-right").starts_with("Harvard (Cite Them Right"));
        assert!(name("chicago-author-date").ends_with("(author-date)"));
        let mut unique: Vec<_> = names.iter().map(|(_, n)| n).collect();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            names.len(),
            "two styles must not have one name"
        );
    }

    #[test]
    fn styles_used_last_come_first_and_only_without_a_search() {
        let recent = ["nature", "gone", "ieee", "cell"].map(str::to_owned);
        let rows = style_rows("", false, "apa", &recent, &[]);
        let first: Vec<&str> = rows
            .iter()
            .take_while(|r| r.section == StyleSection::Recent)
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(first, ["apa", "nature", "ieee"]);
        let installed = rows.len() - first.len();
        assert_eq!(
            installed,
            search_styles("", None).len(),
            "every style is listed below"
        );

        let found = style_rows("lancet", false, "apa", &recent, &[]);
        assert!(!found.is_empty());
        assert!(found.iter().all(|r| r.section == StyleSection::Installed));
    }

    #[test]
    fn styles_that_are_there_are_not_offered_for_download() {
        let online = |id: &str| RepoStyleEntry {
            id: id.into(),
            title: format!("{id} online"),
            format: "numeric".into(),
            fields: Vec::new(),
            updated: None,
            installed: false,
        };
        let online = [online("nature"), online("gut")];
        let rows = style_rows("", true, "apa", &[], &online);
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["gut"]
        );
    }
}
