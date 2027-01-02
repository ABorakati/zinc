//! The panel behind the "Customise" icon: what the List or the Classic view shows. It stays open beside the list, so
//! that one sees each change at once.

use gpui::{
    Anchor, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, Toggled, Window, anchored, deferred, div, point, px,
};
use zn_i18n::{Arg, MsgId};
use zn_ui_state::backend::list_options::{MORE_CARD_FIELDS, MORE_FIELDS};
use zn_ui_state::{AppState, CardDensity, CardOption, CardTileMode, ChildOrder, MenuAction, ViewMode};
use zn_ui_theme::{LogicalStyled, ThemeTokens, WhenExt, focus_ring_shadows, icon, tr, with_alpha};

use crate::ItemsPaneView;
use crate::menus::{TABLE_PICKER_COLUMNS, canonical_column_id, localized_column_label};

const WIDTH: f32 = 364.;
/// Narrower than this, the words no longer fit.
const MIN_WIDTH: f32 = 216.;
const GAP: f32 = 6.;

/// Where the panel goes: beside the list, and never on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Place {
    left: f32,
    width: f32,
    /// There is no room on either side, so the list leaves this much of its width.
    pub taken_from_list: f32,
}

/// `list` is the left and the right edge of the list in the window. In a layout from right to left, the button is at
/// its left edge, and the panel prefers that side.
pub(crate) fn place(list: (f32, f32), window_w: f32, scale: f32, rtl: bool) -> Place {
    let (full, min) = (WIDTH * scale, MIN_WIDTH * scale);
    let free_left = list.0 - GAP - 8.;
    let free_right = window_w - list.1 - GAP - 8.;
    let (near, far) = if rtl { (free_left, free_right) } else { (free_right, free_left) };
    let on_near = near >= full || near >= far;
    let free = if on_near { near } else { far };
    if free >= min {
        let width = full.min(free);
        let left = if on_near == rtl { list.0 - GAP - width } else { list.1 + GAP };
        return Place { left, width, taken_from_list: 0. };
    }
    let width = full.min((list.1 - list.0) * 0.5).max(min);
    let left = if rtl { list.0 + GAP } else { list.1 - GAP - width };
    Place { left, width, taken_from_list: width + 2. * GAP }
}

/// The place of the open panel.
pub(crate) fn open_place(
    this: &ItemsPaneView,
    theme: &ThemeTokens,
    window: &Window,
    cx: &Context<ItemsPaneView>,
) -> Option<Place> {
    let list = this.sort_bar.get();
    (this.new_tab.is_none() && this.state.read(cx).customise_open && list.size.width > px(0.)).then(|| {
        let edges = (f32::from(list.left()), f32::from(list.right()));
        place(edges, f32::from(window.viewport_size().width), theme.scale, theme.dir == zn_ui_theme::Dir::Rtl)
    })
}

struct Panel<'a> {
    state: &'a Entity<AppState>,
    st: &'a AppState,
    theme: &'a ThemeTokens,
}

impl Panel<'_> {
    fn heading(&self, label: MsgId) -> Div {
        div()
            .text_size(px(11.5 * self.theme.scale))
            .font_weight(FontWeight::MEDIUM)
            .text_color(self.theme.muted_foreground)
            .child(tr(label))
    }

    /// A word that is pressed or not. `one_of`: pressing it releases its neighbours.
    fn chip(&self, label: SharedString, action: MenuAction, one_of: bool) -> impl IntoElement + use<> {
        let theme = self.theme;
        let on = self.st.is_option_on(&action);
        let (ring, state) = (focus_ring_shadows(theme), self.state.clone());
        let hover = with_alpha(theme.foreground, 0.06);
        let id = SharedString::from(format!("customise-{action:?}"));
        let selector = id.to_string();
        let chip = div()
            .id(id)
            .debug_selector(move || selector)
            .tab_index(0)
            .role(if one_of { Role::RadioButton } else { Role::CheckBox })
            .aria_label(label.clone())
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .flex()
            .flex_none()
            .items_center()
            .h(px(theme.fixed_height(24.)))
            .px(px(9.))
            .rounded(px(if one_of { theme.radius_md } else { 12. * theme.scale }))
            .border_1()
            .cursor_pointer()
            .focus_visible(move |s| s.shadow(ring))
            .text_size(px(12. * theme.scale))
            .whitespace_nowrap();
        let chip = match (on, one_of) {
            (true, true) => chip.bg(theme.background).border_color(theme.border).text_color(theme.foreground),
            (true, false) => chip
                .bg(with_alpha(theme.primary, 0.14))
                .border_color(with_alpha(theme.primary, 0.45))
                .text_color(theme.primary),
            (false, true) => chip.border_color(gpui::transparent_black()).text_color(theme.muted_foreground),
            (false, false) => {
                chip.border_color(with_alpha(theme.foreground, 0.16)).text_color(theme.muted_foreground)
            }
        };
        chip
            .when(!on, |d| d.hover(move |s| s.bg(hover)))
            .on_click(move |_, _, cx| state.update(cx, |st, cx| st.run_menu_action(action.clone(), cx)))
            .child(label)
    }

    /// One line: what it is about, and the choices.
    fn choice<const N: usize>(&self, label: MsgId, choices: [(MsgId, MenuAction); N]) -> Div {
        let choices = choices.map(|(label, action)| self.chip(tr(label), action, true));
        div()
            .flex()
            .flex_row_dir(self.theme.dir)
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .child(self.heading(label))
            .child(
                div()
                    .flex()
                    .flex_row_dir(self.theme.dir)
                    .p(px(2.))
                    .rounded(px(self.theme.radius_lg))
                    .bg(self.theme.muted)
                    .children(choices),
            )
    }

    fn chips(&self, label: MsgId, chips: impl IntoIterator<Item = (SharedString, MenuAction)>) -> Div {
        let chips = chips.into_iter().map(|(label, action)| self.chip(label, action, false));
        div().flex().flex_col().gap(px(6.)).child(self.heading(label)).child(
            div().flex().flex_row_dir(self.theme.dir).flex_wrap().gap(px(5.)).children(chips),
        )
    }

    /// The fields that plugins add, and those that are not wanted often. Of these only the chosen ones show at first.
    fn more(&self, rare: impl Iterator<Item = &'static str>, toggle: fn(String) -> MenuAction) -> [Option<Div>; 2] {
        let of_plugins: Vec<_> =
            self.st.plugin_fields().map(|column| (column.label.clone().into(), toggle(column.id.clone()))).collect();
        let open = self.st.customise_more;
        let rare: Vec<_> = rare
            .map(|id| (localized_column_label(id), toggle(id.to_owned())))
            .filter(|(_, action)| open || self.st.is_option_on(action))
            .collect();
        [
            (!of_plugins.is_empty()).then(|| self.chips(MsgId::CustomiseFromPlugins, of_plugins)),
            (!rare.is_empty()).then(|| self.chips(MsgId::CustomiseMore, rare)),
        ]
    }

    fn more_link(&self) -> impl IntoElement + use<> {
        let label = if self.st.customise_more { MsgId::CustomiseLess } else { MsgId::CustomiseMore };
        self.link_to(label, "customise-more".to_owned(), |st, cx| {
            st.customise_more = !st.customise_more;
            cx.notify();
        })
    }

    /// Something that is done once.
    fn link(&self, label: MsgId, action: MenuAction) -> impl IntoElement + use<> {
        self.link_to(label, format!("customise-{action:?}"), move |st, cx| st.run_menu_action(action.clone(), cx))
    }

    fn link_to<F: Fn(&mut AppState, &mut Context<AppState>) + 'static>(
        &self,
        label: MsgId,
        selector: String,
        run: F,
    ) -> impl IntoElement + use<F> {
        let (ring, state) = (focus_ring_shadows(self.theme), self.state.clone());
        let fg = self.theme.foreground;
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .tab_index(0)
            .role(Role::Button)
            .aria_label(tr(label))
            .cursor_pointer()
            .rounded(px(self.theme.radius_sm))
            .focus_visible(move |s| s.shadow(ring))
            .text_size(px(11.5 * self.theme.scale))
            .text_color(self.theme.muted_foreground)
            .hover(move |s| s.text_color(fg))
            .on_click(move |_, _, cx| state.update(cx, |st, cx| run(st, cx)))
            .child(tr(label))
    }

    /// The tags with a check box: each with a pencil that opens its dialog, and a link for a new one.
    fn tags(&self, add: MsgId, toggle: fn(String) -> MenuAction) -> Div {
        let chips = self.st.tag_columns.iter().map(|column| {
            let (ring, state, tag) = (focus_ring_shadows(self.theme), self.state.clone(), column.tag.clone());
            let id = SharedString::from(format!("customise-edit-tag-{tag}"));
            let (selector, fg) = (id.to_string(), self.theme.foreground);
            let edit = zn_ui_theme::tf(MsgId::TagColumnEdit, &[("title", Arg::Text(&column.title))]);
            div()
                .flex()
                .flex_row_dir(self.theme.dir)
                .items_center()
                .gap(px(2.))
                .child(self.chip(column.title.clone().into(), toggle(column.id()), false))
                .child(
                    div()
                        .id(id)
                        .debug_selector(move || selector)
                        .tab_index(0)
                        .role(Role::Button)
                        .aria_label(edit)
                        .p(px(4.))
                        .rounded(px(self.theme.radius_sm))
                        .cursor_pointer()
                        .hover(move |s| s.bg(with_alpha(fg, 0.06)))
                        .focus_visible(move |s| s.shadow(ring))
                        .on_click(move |_, _, cx| {
                            state.update(cx, |st, cx| st.open_tag_column_dialog(Some(tag.clone()), cx));
                        })
                        .child(icon("pencil", 11., self.theme.muted_foreground)),
                )
        });
        let chips: Vec<_> = chips.collect();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(self.heading(MsgId::TagColumns))
            .when(!chips.is_empty(), |d| {
                d.child(div().flex().flex_row_dir(self.theme.dir).flex_wrap().gap(px(5.)).children(chips))
            })
            .child(self.links().child(self.link(add, MenuAction::OpenTagColumnDialog(None))))
    }

    fn links(&self) -> Div {
        div().flex().flex_row_dir(self.theme.dir).flex_wrap().gap_x(px(14.)).gap_y(px(4.))
    }

    fn order(&self) -> Div {
        self.choice(
            MsgId::CardChildOrder,
            [
                (MsgId::CardChildOrderDate, MenuAction::SetChildOrder(ChildOrder::ByDate)),
                (MsgId::CardChildOrderTitle, MenuAction::SetChildOrder(ChildOrder::ByTitle)),
            ],
        )
    }

    fn cards(&self, panel: gpui::Stateful<Div>) -> gpui::Stateful<Div> {
        let option = |(label, option)| (tr(label), MenuAction::ToggleCardOption(option));
        let fields = [
            (MsgId::ListStarTooltip, CardOption::Star),
            (MsgId::ColTags, CardOption::Tags),
            (MsgId::ColPublication, CardOption::Venue),
            (MsgId::ItemPaneSecAbstract, CardOption::Abstract),
            (MsgId::ColDoi, CardOption::Doi),
            (MsgId::ColCitekey, CardOption::Citekey),
            (MsgId::CustomiseIcons, CardOption::Icons),
            (MsgId::CustomiseSiteIcons, CardOption::SiteIcons),
            (MsgId::CustomiseUnread, CardOption::Unread),
        ];
        let buttons = [
            (MsgId::ItemMenuOpenPdf, CardOption::OpenButton),
            (MsgId::CardOptActionWebpage, CardOption::WebpageButton),
            (MsgId::ItemMenuCopyBibliography, CardOption::CiteButton),
            (MsgId::CardOptActionQuickCopy, CardOption::QuickCopyButton),
        ];
        panel
            .child(self.choice(
                MsgId::CardDensityLabel,
                [
                    (MsgId::CardDensityComfortable, MenuAction::SetCardDensity(CardDensity::Comfortable)),
                    (MsgId::CardDensityCompact, MenuAction::SetCardDensity(CardDensity::Compact)),
                ],
            ))
            .child(self.choice(
                MsgId::SettingsPreviewLabel,
                [
                    (MsgId::CardPreviewPdfAndSite, MenuAction::SetCardPreview(CardTileMode::PdfOrSite)),
                    (MsgId::CardPreviewPdfOnly, MenuAction::SetCardPreview(CardTileMode::PdfOnly)),
                    (MsgId::CommonOff, MenuAction::SetCardPreview(CardTileMode::Off)),
                ],
            ))
            .child(self.order())
            .child(self.chips(
                MsgId::ListCompactFields,
                fields.into_iter().map(option).chain([(tr(MsgId::CustomiseCheckboxes), MenuAction::ToggleListCheckboxes)]),
            ))
            .child(self.tags(MsgId::TagColumnAddToCards, MenuAction::ToggleCardField))
            .children(self.more(MORE_CARD_FIELDS.iter().chain(MORE_FIELDS).copied(), MenuAction::ToggleCardField).into_iter().flatten())
            .child(self.chips(MsgId::ChromeActionButtons, buttons.into_iter().map(option)))
            .child(
                self.links()
                    .child(self.more_link())
                    .child(self.link(MsgId::ChromeResetDefaultsBtn, MenuAction::ResetCardDefaults)),
            )
    }

    fn table(&self, panel: gpui::Stateful<Div>) -> gpui::Stateful<Div> {
        let shown = &self.st.visible_columns;
        // The title is always there.
        let columns = TABLE_PICKER_COLUMNS.iter().filter(|(id, _)| *id != "title").map(|(id, _)| {
            let column = shown.iter().find(|column| canonical_column_id(column) == *id);
            let column = column.cloned().unwrap_or_else(|| (*id).to_owned());
            (localized_column_label(id), MenuAction::ToggleColumn(column))
        });
        let checkboxes = (tr(MsgId::CustomiseCheckboxes), MenuAction::ToggleListCheckboxes);
        panel
            .child(self.order())
            .child(self.chips(MsgId::ListVisibleColumns, columns.chain([checkboxes])))
            .child(self.tags(MsgId::TagColumnAddToTable, MenuAction::ToggleColumn))
            .children(self.more(MORE_FIELDS.iter().copied(), MenuAction::ToggleColumn).into_iter().flatten())
            .child(
                self.links()
                    .child(self.more_link())
                    .child(self.link(MsgId::ListAutofitAllColumns, MenuAction::AutofitAllColumns))
                    .child(self.link(MsgId::ListFitColumnsToWindow, MenuAction::FitColumnsToWindow))
                    .child(self.link(MsgId::ListRestoreDefaultColumns, MenuAction::RestoreColumnOrder)),
            )
    }
}

/// The open panel.
pub(crate) fn render(
    this: &ItemsPaneView,
    theme: &ThemeTokens,
    place: Place,
    window: &Window,
    cx: &Context<ItemsPaneView>,
) -> impl IntoElement + use<> {
    let st = this.state.read(cx);
    let panel = Panel { state: &this.state, st, theme };
    let (state, button) = (this.state.clone(), this.customise_button.clone());
    let is_cards = st.view_mode == ViewMode::Cards;
    let body = div()
        .id("customise-panel")
        .debug_selector(|| "customise-panel".into())
        .role(Role::Dialog)
        .aria_label(tr(if is_cards { MsgId::ListCustomiseCards } else { MsgId::MenuCustomiseClassic }))
        .occlude()
        .w(px(place.width))
        .max_h(window.viewport_size().height - px(16.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(10.))
        .p(px(12.))
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .shadow(theme.raised_shadow())
        .on_mouse_down_out(move |press, _, cx| {
            if !button.get().contains(&press.position) {
                state.update(cx, |st, cx| {
                    st.customise_open = false;
                    cx.notify();
                });
            }
        });
    let body = if is_cards { panel.cards(body) } else { panel.table(body) };
    let bar = this.sort_bar.get();
    // On the list, the button stays free.
    let top = if place.taken_from_list > 0. { bar.bottom() + px(GAP) } else { bar.top() };
    let corner = point(px(place.left), top);
    deferred(anchored().anchor(Anchor::TopLeft).position(corner).snap_to_window_with_margin(px(8.)).child(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_never_lies_on_the_list() {
        // The list in the window, with what is open beside it: both panes, one of them, none, and very large text.
        let windows = [((327., 955.), 1370.), ((327., 857.), 870.), ((82., 530.), 870.), ((82., 857.), 870.)];
        for (list, window_w) in windows {
            for scale in [0.8, 1., 1.6] {
                for rtl in [false, true] {
                    // The mirrored layout has the same gaps on the other side.
                    let list = if rtl { (window_w - list.1, window_w - list.0) } else { list };
                    let place = place(list, window_w, scale, rtl);
                    let (from, to) = (place.left, place.left + place.width);
                    let (left, right) =
                        if rtl { (list.0 + place.taken_from_list, list.1) } else { (list.0, list.1 - place.taken_from_list) };
                    assert!(to <= left || from >= right, "{list:?} {window_w} {scale} {rtl}: {place:?}");
                    assert!(from >= 0. && to <= window_w && place.width >= MIN_WIDTH * scale, "{place:?}");
                }
            }
        }
        // Beside the button when there is room, over the sidebar otherwise.
        assert!(place((327., 955.), 1370., 1., false).left > 955.);
        assert!(place((327., 857.), 870., 1., false).left < 327.);
    }
}
