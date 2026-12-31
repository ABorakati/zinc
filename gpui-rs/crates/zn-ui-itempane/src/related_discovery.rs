//! Discovery sub-tabs in the item pane's Related section: Citing Articles ("Cited By") and
//! Related Records backed by OpenAlex (with instant built-in demo data in demo mode).

use std::collections::HashMap;

use gpui::{
    AnyElement, AsyncApp, Context, Div, FontWeight, SharedString, WeakEntity, div, prelude::*, px,
};
use zn_db::db::items::ItemSummary;
use zn_ui_reader::references_engine::{
    CitedByEntry, demo_cited_by_for_title, demo_related_works_for_title, fetch_openalex_cited_by,
    fetch_openalex_related_works, match_cited_by_to_library,
};
use zn_ui_state::ToastKind;
use zn_ui_theme::bidi::safe_truncate_chars;
use zn_ui_theme::{ThemeTokens, icon, icon_button, with_alpha};

use crate::ItemPaneView;
use crate::util::{normalize_doi, open_external_url_in_app};

/// Maximum number of `(item_key, doi)` discovery records kept in memory per pane.
pub(crate) const DISCOVERY_CACHE_CAP: usize = 64;

/// Active sub-tab inside the Related section of the item pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RelatedSubTab {
    #[default]
    Linked,
    Similar,
    CitedBy,
    RelatedRecords,
}

impl RelatedSubTab {
    pub fn label(self) -> SharedString {
        use zn_i18n::MsgId;
        zn_ui_theme::tr(match self {
            Self::Linked => MsgId::RelatedTabLinked,
            Self::Similar => MsgId::RelatedTabSimilar,
            Self::CitedBy => MsgId::RelatedTabCitedBy,
            Self::RelatedRecords => MsgId::RelatedTabRecords,
        })
    }
}

/// Lifecycle state for a single discovery tab lookup.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DiscoveryStatus {
    #[default]
    Idle,
    Loading,
    Ready,
    Error(String),
}

/// Cached Citing Articles and Related Records for one `(item_key, doi)` pair.
#[derive(Debug, Clone, Default)]
pub struct ItemDiscovery {
    pub cited_by_status: DiscoveryStatus,
    pub cited_by: Vec<CitedByEntry>,
    pub related_status: DiscoveryStatus,
    pub related_works: Vec<CitedByEntry>,
}

/// Bounded in-memory cache of OpenAlex / demo discovery results keyed by `(item_key, doi)`.
#[derive(Debug, Clone, Default)]
pub struct DiscoveryCache {
    entries: HashMap<String, ItemDiscovery>,
}

/// Build the cache key combining an item's key and its normalized lowercase DOI so editing or
/// adding a DOI invalidates stale results automatically.
pub fn discovery_cache_key(item_key: &str, doi: &str) -> String {
    let clean_doi = normalize_doi(doi).to_ascii_lowercase();
    format!("{item_key}\u{1}{clean_doi}")
}

impl DiscoveryCache {
    pub fn get(&self, item_key: &str, doi: &str) -> Option<&ItemDiscovery> {
        let key = discovery_cache_key(item_key, doi);
        self.entries.get(&key)
    }

    pub fn entry_mut(&mut self, item_key: &str, doi: &str) -> &mut ItemDiscovery {
        let key = discovery_cache_key(item_key, doi);
        if !self.entries.contains_key(&key) && self.entries.len() >= DISCOVERY_CACHE_CAP {
            self.entries.clear();
        }
        self.entries.entry(key).or_default()
    }

    pub fn status(&self, item_key: &str, doi: &str, tab: RelatedSubTab) -> DiscoveryStatus {
        if matches!(tab, RelatedSubTab::Linked | RelatedSubTab::Similar) {
            return DiscoveryStatus::Ready;
        }
        let Some(rec) = self.get(item_key, doi) else {
            return DiscoveryStatus::Idle;
        };
        match tab {
            RelatedSubTab::Linked | RelatedSubTab::Similar => DiscoveryStatus::Ready,
            RelatedSubTab::CitedBy => rec.cited_by_status.clone(),
            RelatedSubTab::RelatedRecords => rec.related_status.clone(),
        }
    }

    /// Returns the number of cached entries for `tab` once it has finished loading.
    pub fn count(&self, item_key: &str, doi: &str, tab: RelatedSubTab) -> Option<usize> {
        let rec = self.get(item_key, doi)?;
        match tab {
            RelatedSubTab::Linked | RelatedSubTab::Similar => None,
            RelatedSubTab::CitedBy => {
                (rec.cited_by_status == DiscoveryStatus::Ready).then_some(rec.cited_by.len())
            }
            RelatedSubTab::RelatedRecords => {
                (rec.related_status == DiscoveryStatus::Ready).then_some(rec.related_works.len())
            }
        }
    }

    pub fn entries_for(&self, item_key: &str, doi: &str, tab: RelatedSubTab) -> &[CitedByEntry] {
        let Some(rec) = self.get(item_key, doi) else {
            return &[];
        };
        match tab {
            RelatedSubTab::Linked | RelatedSubTab::Similar => &[],
            RelatedSubTab::CitedBy => &rec.cited_by,
            RelatedSubTab::RelatedRecords => &rec.related_works,
        }
    }

    pub fn set_loading(&mut self, item_key: &str, doi: &str, tab: RelatedSubTab) {
        if matches!(tab, RelatedSubTab::Linked | RelatedSubTab::Similar) {
            return;
        }
        let rec = self.entry_mut(item_key, doi);
        match tab {
            RelatedSubTab::Linked | RelatedSubTab::Similar => {}
            RelatedSubTab::CitedBy => rec.cited_by_status = DiscoveryStatus::Loading,
            RelatedSubTab::RelatedRecords => rec.related_status = DiscoveryStatus::Loading,
        }
    }

    pub fn set_ready(
        &mut self,
        item_key: &str,
        doi: &str,
        tab: RelatedSubTab,
        entries: Vec<CitedByEntry>,
    ) {
        let rec = self.entry_mut(item_key, doi);
        match tab {
            RelatedSubTab::Linked | RelatedSubTab::Similar => {}
            RelatedSubTab::CitedBy => {
                rec.cited_by = entries;
                rec.cited_by_status = DiscoveryStatus::Ready;
            }
            RelatedSubTab::RelatedRecords => {
                rec.related_works = entries;
                rec.related_status = DiscoveryStatus::Ready;
            }
        }
    }

    pub fn set_error(&mut self, item_key: &str, doi: &str, tab: RelatedSubTab, error: String) {
        let rec = self.entry_mut(item_key, doi);
        match tab {
            RelatedSubTab::Linked | RelatedSubTab::Similar => {}
            RelatedSubTab::CitedBy => rec.cited_by_status = DiscoveryStatus::Error(error),
            RelatedSubTab::RelatedRecords => rec.related_status = DiscoveryStatus::Error(error),
        }
    }

    pub fn reset_tab(&mut self, item_key: &str, doi: &str, tab: RelatedSubTab) {
        let key = discovery_cache_key(item_key, doi);
        let Some(rec) = self.entries.get_mut(&key) else {
            return;
        };
        match tab {
            RelatedSubTab::Linked | RelatedSubTab::Similar => {}
            RelatedSubTab::CitedBy => {
                rec.cited_by.clear();
                rec.cited_by_status = DiscoveryStatus::Idle;
            }
            RelatedSubTab::RelatedRecords => {
                rec.related_works.clear();
                rec.related_status = DiscoveryStatus::Idle;
            }
        }
    }

    /// Re-run library matching on cached results for `(item_key, doi)` after items are added or
    /// removed from the open library.
    pub fn rematch_library(&mut self, item_key: &str, doi: &str, library_items: &[ItemSummary]) {
        let key = discovery_cache_key(item_key, doi);
        let Some(rec) = self.entries.get_mut(&key) else {
            return;
        };
        for entry in &mut rec.cited_by {
            entry.in_library_key = None;
        }
        match_cited_by_to_library(&mut rec.cited_by, library_items);
        for entry in &mut rec.related_works {
            entry.in_library_key = None;
        }
        match_cited_by_to_library(&mut rec.related_works, library_items);
    }

#[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Synchronously populate both Cited By and Related Records from built-in demo data and match
/// them against `library_items`.
pub fn populate_demo_discovery(
    cache: &mut DiscoveryCache,
    item_key: &str,
    doi: &str,
    title: &str,
    library_items: &[ItemSummary],
) {
    let mut cited = demo_cited_by_for_title(title);
    match_cited_by_to_library(&mut cited, library_items);
    cache.set_ready(item_key, doi, RelatedSubTab::CitedBy, cited);

    let mut related = demo_related_works_for_title(title);
    match_cited_by_to_library(&mut related, library_items);
    cache.set_ready(item_key, doi, RelatedSubTab::RelatedRecords, related);
}

/// Ensure discovery results for `tab` are loaded (or loading) for the given item.
///
/// In demo mode, populates both Cited By and Related Records synchronously. Outside demo mode,
/// fetches from OpenAlex on the background executor when a DOI is present.
pub(crate) fn ensure_discovery_loaded(
    view: &mut ItemPaneView,
    tab: RelatedSubTab,
    item_key: &str,
    doi: &str,
    title: &str,
    cx: &mut Context<ItemPaneView>,
) {
    if matches!(tab, RelatedSubTab::Linked | RelatedSubTab::Similar) || item_key.is_empty() {
        return;
    }

    let clean_doi = normalize_doi(doi);
    let status = view.discovery_cache.status(item_key, &clean_doi, tab);
    if matches!(status, DiscoveryStatus::Loading | DiscoveryStatus::Ready) {
        return;
    }

    let (is_demo, library_items) = {
        let s = view.state.read(cx);
        (s.is_demo, s.items.clone())
    };

    if is_demo {
        populate_demo_discovery(
            &mut view.discovery_cache,
            item_key,
            &clean_doi,
            title,
            &library_items,
        );
        cx.notify();
        return;
    }

    if clean_doi.is_empty() {
        return;
    }

    view.discovery_cache.set_loading(item_key, &clean_doi, tab);
    cx.notify();

    let item_key_owned = item_key.to_owned();
    let doi_owned = clean_doi.clone();
    let doi_for_bg = clean_doi;

    cx.spawn(async move |this: WeakEntity<ItemPaneView>, cx: &mut AsyncApp| {
        let result = cx
            .background_executor()
            .spawn(async move {
                match tab {
                    RelatedSubTab::CitedBy => {
                        fetch_openalex_cited_by(&doi_for_bg).map_err(|e| e.to_string())
                    }
                    RelatedSubTab::RelatedRecords => {
                        fetch_openalex_related_works(&doi_for_bg).map_err(|e| e.to_string())
                    }
                    RelatedSubTab::Linked | RelatedSubTab::Similar => Ok(Vec::new()),
                }
            })
            .await;

        let _ = this.update(cx, |view, cx| {
            match result {
                Ok(mut entries) => {
                    let items = view.state.read(cx).items.clone();
                    match_cited_by_to_library(&mut entries, &items);
                    view.discovery_cache
                        .set_ready(&item_key_owned, &doi_owned, tab, entries);
                }
                Err(err) => {
                    view.discovery_cache
                        .set_error(&item_key_owned, &doi_owned, tab, err);
                }
            }
            cx.notify();
        });
    })
    .detach();
}

/// Clear cached data for `tab` and trigger a fresh lookup.
pub(crate) fn refresh_discovery(
    view: &mut ItemPaneView,
    tab: RelatedSubTab,
    item_key: &str,
    doi: &str,
    title: &str,
    cx: &mut Context<ItemPaneView>,
) {
    if matches!(tab, RelatedSubTab::Linked | RelatedSubTab::Similar) || item_key.is_empty() {
        return;
    }
    let clean_doi = normalize_doi(doi);
    view.discovery_cache.reset_tab(item_key, &clean_doi, tab);
    ensure_discovery_loaded(view, tab, item_key, &clean_doi, title, cx);
}

fn format_citation_label(count: u64) -> String {
    let num = format_with_commas(count);
    zn_ui_theme::tr_plural(
        zn_i18n::MsgId::RelatedCitationCount,
        count,
        &[("count", zn_i18n::Arg::Text(&num))],
    )
    .to_string()
}

fn format_with_commas(n: u64) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_authors_summary(authors: &[String]) -> String {
    let trimmed: Vec<&str> = authors
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    match trimmed.len() {
        0 => String::new(),
        1..=3 => trimmed.join(", "),
        _ => format!("{}, {} et al.", trimmed[0], trimmed[1]),
    }
}

fn format_entry_subtitle(entry: &CitedByEntry) -> String {
    let mut parts = Vec::new();
    let authors = format_authors_summary(&entry.authors);
    if !authors.is_empty() {
        parts.push(authors);
    }
    if let Some(venue) = entry.venue.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(venue.to_owned());
    }
    if let Some(year) = entry.year.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(year.to_owned());
    }
    parts.join(" · ")
}

fn render_status_card(
    icon_name: &str,
    icon_color: gpui::Hsla,
    heading: &str,
    detail: Option<String>,
    action: Option<AnyElement>,
    theme: &ThemeTokens,
) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(6.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card)
        .p(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(icon(icon_name, 13., icon_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(heading.to_owned()),
                ),
        )
        .when_some(detail, |d, msg| {
            d.child(
                div()
                    .text_size(px(11. * theme.scale))
                    .line_height(px(15. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(msg),
            )
        })
        .when_some(action, |d, el| d.child(div().flex().pt(px(2.)).child(el)))
}

fn render_discovery_card(
    idx: usize,
    tab: RelatedSubTab,
    entry: &CitedByEntry,
    parent_item_key: &str,
    parent_doi: &str,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> impl IntoElement + use<> {
    let tab_slug = match tab {
        RelatedSubTab::Linked => "linked",
        RelatedSubTab::Similar => "similar",
        RelatedSubTab::CitedBy => "cited",
        RelatedSubTab::RelatedRecords => "related",
    };
    let subtitle = format_entry_subtitle(entry);
    let hover_bg = theme.accent;

    let mut left_badges = div().flex().flex_wrap().items_center().gap(px(5.));
    if let Some(count) = entry.citation_count {
        left_badges = left_badges.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(3.))
                .rounded_full()
                .bg(theme.warning)
                .px(px(6.))
                .py(px(1.5))
                .child(icon("quote", 10., theme.warning_foreground))
                .child(
                    div()
                        .text_size(px(10. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.warning_foreground)
                        .whitespace_nowrap()
                        .child(format_citation_label(count)),
                ),
        );
    }

    let mut right_actions = div().flex().flex_none().items_center().gap(px(4.));
    if let Some(ref lib_key) = entry.in_library_key {
        let key_open = lib_key.clone();
        right_actions = right_actions.child(
            div()
                .id(SharedString::from(format!("ip-disc-open-{tab_slug}-{idx}")))
                .flex()
                .flex_none()
                .h(px(22.))
                .items_center()
                .gap(px(3.))
                .rounded_full()
                .bg(theme.success)
                .px(px(7.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.state.update(cx, |s, cx| {
                        let pos = s.items.iter().position(|it| it.key == key_open).unwrap_or(0);
                        s.select_item(key_open.clone(), pos, false, false, cx);
                    });
                }))
                .child(icon("check", 10.5, theme.success_foreground))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.success_foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::RelatedInLibrary)),
                ),
        );
    } else if let Some(ref entry_doi) = entry.doi {
        let doi_add = normalize_doi(entry_doi);
        if !doi_add.is_empty() {
            let parent_key_owned = parent_item_key.to_owned();
            let parent_doi_owned = parent_doi.to_owned();
            right_actions = right_actions.child(
                div()
                    .id(SharedString::from(format!("ip-disc-add-{tab_slug}-{idx}")))
                    .flex()
                    .flex_none()
                    .h(px(22.))
                    .items_center()
                    .gap(px(3.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_soft)
                    .px(px(7.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.state.update(cx, |s, cx| {
                            s.add_by_identifier_live(&doi_add, cx);
                        });
                        let items = this.state.read(cx).items.clone();
                        this.discovery_cache
                            .rematch_library(&parent_key_owned, &parent_doi_owned, &items);
                        cx.notify();
                    }))
                    .child(icon("plus", 10.5, theme.primary))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonAdd)),
                    ),
            );
        }
    }

    if let Some(ref entry_doi) = entry.doi {
        let clean = normalize_doi(entry_doi);
        if !clean.is_empty() {
            let url = format!("https://doi.org/{clean}");
            right_actions = right_actions.child(
                icon_button(
                    SharedString::from(format!("ip-disc-ext-{tab_slug}-{idx}")),
                    "external-link",
                    22.,
                    11.5,
                    false,
                    false,
                    theme,
                )
                .tooltip(crate::header::text_tooltip(url.clone()))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    if let Err(err) = open_external_url_in_app(&url, cx) {
                        this.state.update(cx, |s, cx| {
                            s.toast(
                                zn_ui_theme::tr(zn_i18n::MsgId::StateCouldNotOpenLink),
                                Some(err),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                })),
            );
        }
    }

    let title = if entry.title.trim().is_empty() {
        zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneUntitled).to_string()
    } else {
        entry.title.clone()
    };

    div()
        .id(SharedString::from(format!("ip-disc-card-{tab_slug}-{idx}")))
        .flex()
        .flex_none()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(4.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.background)
        .p(px(10.))
        .child(
            div()
                .font_family(theme.font_title.clone())
                .text_size(px(12. * theme.scale))
                .line_height(px(16. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(title),
        )
        .when(!subtitle.is_empty(), |card| {
            card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .min_w_0()
                    .child(icon(
                        if entry.authors.len() > 1 {
                            "users"
                        } else {
                            "user"
                        },
                        11.,
                        theme.muted_foreground,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(subtitle),
                    ),
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .w_full()
                .pt(px(2.))
                .child(left_badges)
                .child(right_actions),
        )
}

/// Render the Citing Articles ("Cited By") or Related Records body inside the Related section.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_discovery_list(
    view: &ItemPaneView,
    tab: RelatedSubTab,
    item_key: &str,
    doi: &str,
    title: &str,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let is_demo = view.state.read(cx).is_demo;
    let clean_doi = normalize_doi(doi);
    let status = view.discovery_cache.status(item_key, &clean_doi, tab);
    let entries = view
        .discovery_cache
        .entries_for(item_key, &clean_doi, tab)
        .to_vec();

    let mut container = div().flex().flex_col().w_full().gap(px(6.));

    if !is_demo && clean_doi.is_empty() {
        return container.child(render_status_card(
            "alert-circle",
            theme.muted_foreground,
            zn_ui_theme::tr(zn_i18n::MsgId::RelatedNoDoi).as_ref(),
            Some(zn_ui_theme::tr(zn_i18n::MsgId::RelatedNoDoiDesc).to_string()),
            None,
            theme,
        ));
    }

    // Compact utility row with source hint and manual Refresh button.
    let source_icon = match tab {
        RelatedSubTab::CitedBy => "quote",
        RelatedSubTab::RelatedRecords | RelatedSubTab::Similar => "sparkles",
        RelatedSubTab::Linked => "link-2",
    };
    let source_label = if is_demo {
        zn_ui_theme::tr(zn_i18n::MsgId::RelatedDemoPreview).to_string()
    } else if status == DiscoveryStatus::Ready {
        format!("OpenAlex · {}", entries.len())
    } else {
        "OpenAlex".to_owned()
    };

    let ref_key = item_key.to_owned();
    let ref_doi = clean_doi.clone();
    let ref_title = title.to_owned();
    let refresh_btn = icon_button(
        SharedString::from(match tab {
            RelatedSubTab::CitedBy => "ip-rel-refresh-cited-by",
            RelatedSubTab::RelatedRecords => "ip-rel-refresh-related",
            RelatedSubTab::Similar => "ip-rel-refresh-similar",
            RelatedSubTab::Linked => "ip-rel-refresh-linked",
        }),
        "rotate-cw",
        22.,
        11.5,
        false,
        false,
        theme,
    )
    .tooltip(crate::header::text_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::CommonRefresh)))
    .on_click(cx.listener(move |this, _ev, _window, cx| {
        refresh_discovery(this, tab, &ref_key, &ref_doi, &ref_title, cx);
    }));

    container = container.child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .w_full()
            .px(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(icon(source_icon, 11., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(source_label),
                    ),
            )
            .child(refresh_btn),
    );

    match status {
        DiscoveryStatus::Idle | DiscoveryStatus::Loading => {
            let label = zn_ui_theme::tr(match tab {
                RelatedSubTab::CitedBy => zn_i18n::MsgId::RelatedLoadingCitedBy,
                RelatedSubTab::RelatedRecords => zn_i18n::MsgId::RelatedLoadingRecords,
                RelatedSubTab::Similar => zn_i18n::MsgId::RelatedLoadingSimilar,
                RelatedSubTab::Linked => zn_i18n::MsgId::RelatedLoading,
            });
            container.child(render_status_card(
                "search",
                theme.muted_foreground,
                label.as_ref(),
                None,
                None,
                theme,
            ))
        }
        DiscoveryStatus::Error(err) => {
            let retry_key = item_key.to_owned();
            let retry_doi = clean_doi.clone();
            let retry_title = title.to_owned();
            let hover_bg = theme.accent;
            let retry_btn = div()
                .id(SharedString::from("ip-rel-disc-retry"))
                .flex()
                .flex_none()
                .h(px(24.))
                .items_center()
                .gap(px(4.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .px(px(8.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    refresh_discovery(this, tab, &retry_key, &retry_doi, &retry_title, cx);
                }))
                .child(icon("rotate-cw", 11., theme.foreground))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteRetry)),
                )
                .into_any_element();
            container.child(render_status_card(
                "alert-circle",
                theme.warning_foreground,
                zn_ui_theme::tr(zn_i18n::MsgId::RelatedErrLoad).as_ref(),
                Some(safe_truncate_chars(&err, 180)),
                Some(retry_btn),
                theme,
            ))
        }
        DiscoveryStatus::Ready if entries.is_empty() => {
            let empty_msg = zn_ui_theme::tr(match tab {
                RelatedSubTab::CitedBy => zn_i18n::MsgId::RelatedEmptyCitedBy,
                RelatedSubTab::RelatedRecords => zn_i18n::MsgId::RelatedEmptyRecords,
                RelatedSubTab::Similar => zn_i18n::MsgId::RelatedEmptySimilar,
                RelatedSubTab::Linked => zn_i18n::MsgId::RelatedEmptyLinked,
            });
            container.child(render_status_card(
                "book-open",
                theme.muted_foreground,
                empty_msg.as_ref(),
                None,
                None,
                theme,
            ))
        }
        DiscoveryStatus::Ready => {
            let mut list = div().flex().flex_col().w_full().gap(px(6.));
            for (idx, entry) in entries.iter().enumerate() {
                list = list.child(render_discovery_card(
                    idx,
                    tab,
                    entry,
                    item_key,
                    &clean_doi,
                    theme,
                    cx,
                ));
            }
            container.child(list)
        }
    }
}

fn format_similarity_pill(score: f32) -> String {
    let clamped = if score.is_finite() {
        score.clamp(0.0, 1.0)
    } else {
        0.0
    };
    zn_ui_theme::tf(
        zn_i18n::MsgId::RelatedPctMatch,
        &[("pct", zn_i18n::Arg::Int((clamped * 100.0).round() as i64))],
    )
    .to_string()
}

/// Render instant local "Similar in Library" vector similarity cards inside the Related section.
pub(crate) fn render_similar_in_library(
    view: &ItemPaneView,
    parent_key: &str,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> impl IntoElement + use<> {
    let (similar, indexed_items, indexing, enabled) = {
        let st = view.state.read(cx);
        (
            st.similar_items_in_library(parent_key, 8),
            st.semantic.indexed_items,
            st.semantic.indexing,
            st.semantic.enabled,
        )
    };

    let mut container = div()
        .id("ip-rel-similar-list")
        .debug_selector(|| "ip-rel-similar-list".into())
        .flex()
        .flex_col()
        .w_full()
        .gap(px(6.));

    if similar.is_empty() {
        let hover_bg = theme.accent;
        let build_btn = div()
            .id("ip-rel-build-semantic-index")
            .debug_selector(|| "ip-rel-build-semantic-index".into())
            .flex()
            .flex_none()
            .h(px(26.))
            .items_center()
            .gap(px(5.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.primary_line)
            .bg(theme.primary_soft)
            .px(px(10.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.state.update(cx, |s, cx| {
                    s.rebuild_semantic_index(cx);
                });
            }))
            .child(icon("sparkles", 11.5, theme.primary_deep))
            .child(
                div()
                    .text_size(px(11. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.primary_deep)
                    .whitespace_nowrap()
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::RelatedBuildSemIdx)),
            )
            .into_any_element();

        let empty_card = if indexing {
            render_status_card(
                "rotate-cw",
                theme.primary,
                zn_ui_theme::tr(zn_i18n::MsgId::RelatedBuildingSemIdx).as_ref(),
                Some(zn_ui_theme::tr(zn_i18n::MsgId::RelatedBuildingSemIdxDesc).to_string()),
                None,
                theme,
            )
        } else if indexed_items == 0 {
            render_status_card(
                "sparkles",
                theme.primary,
                zn_ui_theme::tr(zn_i18n::MsgId::RelatedSemNotBuilt).as_ref(),
                Some(zn_ui_theme::tr(zn_i18n::MsgId::RelatedSemNotBuiltDesc).to_string()),
                Some(build_btn),
                theme,
            )
        } else if !enabled {
            render_status_card(
                "alert-circle",
                theme.muted_foreground,
                zn_ui_theme::tr(zn_i18n::MsgId::RelatedSemOff).as_ref(),
                Some(zn_ui_theme::tr(zn_i18n::MsgId::RelatedSemOffDesc).to_string()),
                None,
                theme,
            )
        } else {
            render_status_card(
                "book-open",
                theme.muted_foreground,
                zn_ui_theme::tr(zn_i18n::MsgId::RelatedNoSimilarYet).as_ref(),
                Some(zn_ui_theme::tr(zn_i18n::MsgId::RelatedNoSimilarYetDesc).to_string()),
                Some(build_btn),
                theme,
            )
        };
        container = container.child(empty_card);
    } else {
        let hover_bg = theme.accent;
        for (idx, item) in similar.into_iter().enumerate() {
            let title = if item.title.trim().is_empty() {
                zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneUntitled).to_string()
            } else {
                item.title
            };
            let mut subtitle_parts = Vec::new();
            if !item.creators_summary.trim().is_empty() {
                subtitle_parts.push(item.creators_summary);
            }
            if let Some(y) = item.year {
                subtitle_parts.push(y.to_string());
            }
            let subtitle = subtitle_parts.join(" · ");
            let pill_label = format_similarity_pill(item.score);
            let key_open = item.key;

            container = container.child(
                div()
                    .id(SharedString::from(format!("ip-sim-card-{idx}")))
                    .flex()
                    .flex_none()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(px(4.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .p(px(10.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).border_color(theme.primary_line))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        let key = key_open.clone();
                        this.state.update(cx, |s, cx| {
                            let pos = s.items.iter().position(|it| it.key == key).unwrap_or(0);
                            s.select_item(key, pos, false, false, cx);
                        });
                    }))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap(px(6.))
                            .w_full()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(theme.font_title.clone())
                                    .text_size(px(12. * theme.scale))
                                    .line_height(px(16. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .h(px(20.))
                                    .items_center()
                                    .gap(px(3.))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(with_alpha(theme.primary, 0.24))
                                    .bg(theme.primary_soft)
                                    .px(px(7.))
                                    .child(
                                        div()
                                            .text_size(px(10. * theme.scale))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.primary_deep)
                                            .whitespace_nowrap()
                                            .child(pill_label),
                                    ),
                            ),
                    )
                    .when(!subtitle.is_empty(), |card| {
                        card.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .min_w_0()
                                .child(icon("users", 11., theme.muted_foreground))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child(subtitle),
                                ),
                        )
                    }),
            );
        }
    }

    container.child(
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(2.))
            .pt(px(2.))
            .child(icon("sparkles", 10.5, theme.muted_foreground))
            .child(
                div()
                    .text_size(px(10.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::RelatedSimFooter)),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_library_item(key: &str, title: &str, doi: Option<&str>, year: Option<i64>) -> ItemSummary {
        let fields = doi.map(|d| {
            let mut map = serde_json::Map::new();
            map.insert("DOI".to_owned(), serde_json::Value::String(d.to_owned()));
            map
        });
        ItemSummary {
            key: key.to_owned(),
            item_type: "journalArticle".to_owned(),
            title: title.to_owned(),
            creators_summary: "Author A".to_owned(),
            year,
            publication: Some("Journal".to_owned()),
            date_added: String::new(),
            primary_attachment: None,
            attachment_count: 0,
            note_count: 0,
            fields,
            creators: None,
            tags: None,
        }
    }

    #[test]
    fn sub_tab_default_and_labels() {
        assert_eq!(RelatedSubTab::default(), RelatedSubTab::Linked);
        assert_eq!(RelatedSubTab::Linked.label(), "Linked");
        assert_eq!(RelatedSubTab::Similar.label(), "Similar");
        assert_eq!(RelatedSubTab::CitedBy.label(), "Cited By");
        assert_eq!(RelatedSubTab::RelatedRecords.label(), "Related Records");
    }

    #[test]
    fn similar_tab_is_local_and_does_not_use_discovery_cache() {
        let mut cache = DiscoveryCache::default();
        assert_eq!(
            cache.status("ITEM1", "10.1000/aaa", RelatedSubTab::Similar),
            DiscoveryStatus::Ready
        );
        assert_eq!(
            cache.count("ITEM1", "10.1000/aaa", RelatedSubTab::Similar),
            None
        );
        assert!(
            cache
                .entries_for("ITEM1", "10.1000/aaa", RelatedSubTab::Similar)
                .is_empty()
        );
        cache.set_loading("ITEM1", "10.1000/aaa", RelatedSubTab::Similar);
        assert_eq!(
            cache.status("ITEM1", "10.1000/aaa", RelatedSubTab::Similar),
            DiscoveryStatus::Ready
        );
        assert_eq!(format_similarity_pill(0.842), "84% match");
        assert_eq!(format_similarity_pill(1.4), "100% match");
        assert_eq!(format_similarity_pill(-0.2), "0% match");
        assert_eq!(format_similarity_pill(f32::NAN), "0% match");
    }

    #[test]
    fn cache_invalidates_when_doi_changes_and_stays_bounded() {
        let mut cache = DiscoveryCache::default();
        let entry = CitedByEntry {
            title: "Follow-up Study".to_owned(),
            authors: vec!["Smith J".to_owned()],
            year: Some("2025".to_owned()),
            venue: Some("Nature".to_owned()),
            doi: Some("10.1000/follow".to_owned()),
            citation_count: Some(12),
            in_library_key: None,
        };

        cache.set_ready("ITEM1", "https://doi.org/10.1000/AAA", RelatedSubTab::CitedBy, vec![entry]);
        assert_eq!(
            cache.status("ITEM1", "10.1000/aaa", RelatedSubTab::CitedBy),
            DiscoveryStatus::Ready
        );
        assert_eq!(
            cache.count("ITEM1", "10.1000/aaa", RelatedSubTab::CitedBy),
            Some(1)
        );
        // Changing the DOI misses the cache cleanly.
        assert_eq!(
            cache.status("ITEM1", "10.1000/bbb", RelatedSubTab::CitedBy),
            DiscoveryStatus::Idle
        );
        assert_eq!(
            cache.count("ITEM1", "10.1000/bbb", RelatedSubTab::CitedBy),
            None
        );

        // Cache stays bounded at DISCOVERY_CACHE_CAP.
        for i in 0..(DISCOVERY_CACHE_CAP + 10) {
            cache.set_ready(
                &format!("K{i:04}"),
                &format!("10.1000/{i}"),
                RelatedSubTab::RelatedRecords,
                Vec::new(),
            );
        }
        assert!(cache.len() <= DISCOVERY_CACHE_CAP);
    }

    #[test]
    fn demo_population_populates_both_tabs_and_matches_library() {
        let mut cache = DiscoveryCache::default();
        let title = "Quiet Paper Demo";
        let demo_cited = demo_cited_by_for_title(title);
        let first_doi = demo_cited
            .first()
            .and_then(|e| e.doi.as_deref())
            .unwrap_or("");
        let lib = vec![sample_library_item(
            "LIB_MATCH_1",
            "Matched Citing Paper",
            (!first_doi.is_empty()).then_some(first_doi),
            Some(2026),
        )];

        populate_demo_discovery(&mut cache, "ITEM_DEMO", "", title, &lib);

        let cited = cache.entries_for("ITEM_DEMO", "", RelatedSubTab::CitedBy);
        let related = cache.entries_for("ITEM_DEMO", "", RelatedSubTab::RelatedRecords);
        assert!(!cited.is_empty());
        assert!(!related.is_empty());
        assert_eq!(
            cache.status("ITEM_DEMO", "", RelatedSubTab::CitedBy),
            DiscoveryStatus::Ready
        );
        assert_eq!(
            cache.status("ITEM_DEMO", "", RelatedSubTab::RelatedRecords),
            DiscoveryStatus::Ready
        );
        if !first_doi.is_empty() {
            assert_eq!(cited[0].in_library_key.as_deref(), Some("LIB_MATCH_1"));
        }

        // Rematching against an empty library clears the stale match.
        cache.rematch_library("ITEM_DEMO", "", &[]);
        let rematched = cache.entries_for("ITEM_DEMO", "", RelatedSubTab::CitedBy);
        assert!(rematched.iter().all(|e| e.in_library_key.is_none()));
    }

    #[test]
    fn formatting_helpers_handle_singular_plural_and_many_authors() {
        assert_eq!(format_citation_label(1), "1 citation");
        assert_eq!(format_citation_label(42), "42 citations");
        assert_eq!(format_citation_label(12345), "12,345 citations");
        assert_eq!(format_authors_summary(&[]), "");
        assert_eq!(format_authors_summary(&["A".into(), "B".into()]), "A, B");
        assert_eq!(
            format_authors_summary(&["A".into(), "B".into(), "C".into(), "D".into()]),
            "A, B et al."
        );
    }
}
