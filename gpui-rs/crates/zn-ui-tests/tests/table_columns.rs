//! Headless end-to-end tests for Classic (table) view horizontal scrolling,
//! synchronized header/body scrolling, horizontal scrollbar dragging, and column
//! header right-click autofit / fit-to-window actions.
//!
//! Never touches `data/library.sqlite`; uses an isolated throwaway library and
//! `EnvIsolationGuard`.

use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, MouseButton, ScrollDelta, ScrollEvent,
    TestAppContext, TouchPhase, VisualTestContext, point, px, size,
};
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{AppState, GroupBy, MenuAction, PersistedPrefs, PopupMenuItem, ViewMode};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_tests::seed_large_library;

const ITEMS: usize = 120;

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ItemsPaneView>,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig<'a>(cx: &'a mut TestAppContext) -> Rig<'a> {
    let fixture = seed_large_library(ITEMS).expect("seed temp library");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));
    let mut r = Rig {
        cx: vcx,
        view,
        state,
        fixture,
        _env: env,
    };
    r.wait_for_full_load();
    r.state.update(r.cx, |st, cx| {
        st.view_mode = ViewMode::Table;
        st.set_group_by(GroupBy::Year, cx);
    });
    r.wait_for_full_load();
    r.settle();
    r
}

fn wide_column_set() -> Vec<String> {
    vec![
        "title".into(),
        "creator".into(),
        "year".into(),
        "publicationTitle".into(),
        "itemType".into(),
        "citationKey".into(),
        "DOI".into(),
        "tags".into(),
        "publisher".into(),
        "dateAdded".into(),
    ]
}

/// The test window is about 1,900 px wide, wider than the columns' default total: make every
/// column but Title 300 px so the table really overflows sideways.
fn widen_beyond_window(st: &mut zn_ui_state::AppState) {
    for id in wide_column_set().into_iter().filter(|id| id != "title") {
        st.column_widths.insert(id, 300.0);
    }
}

impl Rig<'_> {
    fn wait_for_full_load(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            self.state
                .update(self.cx, |st, cx| st.poll_service_events(cx));
            let (loaded, total) = self.cx.read(|cx| {
                let st = self.state.read(cx);
                (st.items.len() as i64, st.total_items)
            });
            if total > 0 && loaded == total {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "list never finished loading: {loaded} of {total}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn redraw(&mut self) {
        let v = self.view.clone();
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(1000.), px(800.)),
            move |_, _| v.into_element(),
        );
    }

    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        self.redraw();
        self.redraw();
    }

    fn hscroll(&self) -> (f32, f32) {
        self.cx.read(|cx| self.view.read(cx).table_horizontal_scroll())
    }

    fn header_scroll_x(&self) -> f32 {
        self.cx.read(|cx| self.view.read(cx).table_header_scroll_x())
    }

    fn hscrollbar(&self) -> Option<zn_ui_list::ScrollbarGeometry> {
        self.cx
            .read(|cx| self.view.read(cx).table_hscrollbar_geometry())
    }

    fn header_bounds(&self) -> Vec<gpui::Bounds<gpui::Pixels>> {
        self.cx.read(|cx| self.view.read(cx).table_header_bounds())
    }

    fn viewport_bounds(&self) -> gpui::Bounds<gpui::Pixels> {
        self.cx
            .read(|cx| self.view.read(cx).table_viewport_bounds())
    }

    fn col_width(&self, id: &str) -> f32 {
        self.cx.read(|cx| {
            self.view
                .read(cx)
                .table_column_widths()
                .into_iter()
                .find(|(cid, _)| cid == id)
                .map(|(_, w)| w)
                .unwrap_or_else(|| panic!("column {id} not found"))
        })
    }

    fn mouse_move(&mut self, p: gpui::Point<gpui::Pixels>, pressed: bool) {
        self.cx.simulate_mouse_move(
            p,
            pressed.then_some(MouseButton::Left),
            Modifiers::default(),
        );
        self.settle();
    }
}

#[gpui::test]
fn horizontal_scrolling_moves_header_and_body_together_and_reaches_last_column(
    cx: &mut TestAppContext,
) {
    let mut r = rig(cx);
    r.state.update(r.cx, |st, cx| {
        st.visible_columns = wide_column_set();
        widen_beyond_window(st);
        cx.notify();
    });
    r.settle();

    // Title keeps its default width instead of being squeezed to fit.
    assert!(
        (r.col_width("title") - 360.0).abs() < 1.0,
        "title width should stay 360px, got {}",
        r.col_width("title")
    );

    let (at0, max_x) = r.hscroll();
    assert_eq!(at0, 0.0);
    assert!(
        max_x > 400.0,
        "10 columns in a 1000px window must overflow horizontally, max_x={max_x}"
    );
    let vp = r.viewport_bounds();
    let headers0 = r.header_bounds();
    assert_eq!(headers0.len(), 10);
    assert!(
        headers0.last().unwrap().right() > vp.right() + px(100.0),
        "last column starts off-screen to the right"
    );
    let first_x0 = f32::from(headers0[0].origin.x);

    // 1. Trackpad / horizontal wheel scrolling moves both body and header together.
    let body_centre = vp.center();
    r.cx.simulate_event(ScrollEvent {
        position: body_centre,
        delta: ScrollDelta::Pixels(point(px(-200.0), px(0.0))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    });
    r.settle();

    let (at1, _) = r.hscroll();
    let hdr_x1 = r.header_scroll_x();
    // GPUI's own wheel handling decides the distance (a simulated 200 px event moves 400 px in
    // the test platform); what matters here is that it scrolls right and the header follows.
    assert!(
        at1 > 50.0,
        "horizontal wheel should scroll the body to the right, got {at1}"
    );
    assert!(
        (at1 + hdr_x1).abs() < 1.0,
        "header scroll ({hdr_x1}) must match body scroll (-{at1})"
    );
    let headers1 = r.header_bounds();
    let first_shift = first_x0 - f32::from(headers1[0].origin.x);
    assert!(
        (first_shift - at1).abs() < 2.0,
        "header cell moved by {first_shift}, expected {at1}"
    );

    // 2. Shift + vertical wheel scrolls horizontally without scrolling vertically.
    let vfrac_before = r
        .cx
        .read(|cx| r.view.read(cx).scroll_fraction())
        .unwrap_or(0.0);
    r.cx.simulate_event(ScrollEvent {
        position: body_centre,
        delta: ScrollDelta::Pixels(point(px(0.0), px(-220.0))),
        modifiers: Modifiers {
            shift: true,
            ..Default::default()
        },
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    });
    r.settle();

    let (at2, _) = r.hscroll();
    let hdr_x2 = r.header_scroll_x();
    let vfrac_after = r
        .cx
        .read(|cx| r.view.read(cx).scroll_fraction())
        .unwrap_or(0.0);
    assert!(
        at2 > at1 + 150.0,
        "shift+wheel should scroll further right: before={at1}, after={at2}"
    );
    assert!(
        (at2 + hdr_x2).abs() < 1.0,
        "header ({hdr_x2}) and body (-{at2}) stay synchronized after shift+wheel"
    );
    assert!(
        (vfrac_after - vfrac_before).abs() < 0.005,
        "shift+wheel must not scroll vertically: before={vfrac_before}, after={vfrac_after}"
    );

    // 3. Dragging the horizontal scrollbar thumb to the right end reaches the last column.
    let hg = r
        .hscrollbar()
        .expect("horizontal scrollbar must appear while overflowing");
    let grab = hg.thumb.center();
    r.mouse_move(grab, false);
    r.cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::default());
    r.settle();
    let far_right = hg.track.right() - px(2.0);
    r.mouse_move(point(far_right, grab.y), true);
    r.cx.simulate_mouse_up(
        point(far_right, grab.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    r.settle();

    let (at_end, max_end) = r.hscroll();
    let hdr_end = r.header_scroll_x();
    assert!(
        (max_end - at_end).abs() < 2.0,
        "dragging horizontal thumb to right end must reach max_x={max_end}, got {at_end}"
    );
    assert!(
        (at_end + hdr_end).abs() < 1.0,
        "header ({hdr_end}) and body (-{at_end}) stay synchronized at right end"
    );
    let headers_end = r.header_bounds();
    let last_hdr = headers_end.last().unwrap();
    assert!(
        last_hdr.right() <= vp.right() + px(2.0) && last_hdr.left() >= vp.left() - px(1.0),
        "last column header ({last_hdr:?}) must be visible inside viewport ({vp:?})"
    );
}

#[gpui::test]
fn fit_columns_to_window_removes_horizontal_overflow(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.state.update(r.cx, |st, cx| {
        st.visible_columns = wide_column_set();
        widen_beyond_window(st);
        cx.notify();
    });
    r.settle();

    let (_, max_before) = r.hscroll();
    assert!(max_before > 400.0, "starts overflowing horizontally");
    assert!(r.hscrollbar().is_some(), "horizontal scrollbar visible before fit");

    // Right-click a column header and confirm the context menu offers the sizing actions.
    let first_hdr_center = r.header_bounds()[0].center();
    r.cx.simulate_mouse_down(first_hdr_center, MouseButton::Right, Modifiers::default());
    r.settle();

    let menu_labels: Vec<String> = r.cx.read(|cx| {
        r.state
            .read(cx)
            .open_menu
            .as_ref()
            .expect("right-clicking a column header opens the column menu")
            .items
            .iter()
            .filter_map(|it| match it {
                PopupMenuItem::Action { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect()
    });
    assert!(menu_labels.iter().any(|l| l == "Autofit this column"));
    assert!(menu_labels.iter().any(|l| l == "Autofit all columns"));
    assert!(menu_labels.iter().any(|l| l == "Fit columns to window"));

    // Run "Fit columns to window".
    r.state.update(r.cx, |st, cx| {
        st.run_menu_action(MenuAction::FitColumnsToWindow, cx);
    });
    r.settle();

    let (at_after, max_after) = r.hscroll();
    assert!(
        max_after < 1.0,
        "Fit columns to window must remove horizontal overflow, got max_x={max_after}"
    );
    assert_eq!(at_after, 0.0);
    assert!(
        r.hscrollbar().is_none(),
        "horizontal scrollbar hides once columns fit"
    );
    let vp = r.viewport_bounds();
    let headers_after = r.header_bounds();
    assert!(
        headers_after.last().unwrap().right() <= vp.right() + px(2.0),
        "all columns fit inside the pane width"
    );
}

#[gpui::test]
fn autofit_this_column_changes_width_and_saves_it(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.state.update(r.cx, |st, cx| {
        st.visible_columns = vec![
            "title".into(),
            "creator".into(),
            "year".into(),
            "DOI".into(),
        ];
        // Deliberately make Year far too wide and DOI far too narrow.
        st.column_widths.insert("year".into(), 420.0);
        st.column_widths.insert("DOI".into(), 56.0);
        cx.notify();
    });
    r.settle();

    assert!((r.col_width("year") - 420.0).abs() < 0.5);
    assert!((r.col_width("DOI") - 56.0).abs() < 0.5);

    // Right-click the Year column header and verify its Autofit action targets "year".
    let year_hdr = r.header_bounds()[2];
    r.cx.simulate_mouse_down(year_hdr.center(), MouseButton::Right, Modifiers::default());
    r.settle();

    let autofit_action = r.cx.read(|cx| {
        r.state
            .read(cx)
            .open_menu
            .as_ref()
            .expect("column menu opened")
            .items
            .iter()
            .find_map(|it| match it {
                PopupMenuItem::Action { label, action, .. } if label == "Autofit this column" => {
                    Some(action.clone())
                }
                _ => None,
            })
            .expect("Autofit this column entry present")
    });
    assert!(
        matches!(&autofit_action, MenuAction::AutofitColumn(col) if col == "year"),
        "expected AutofitColumn(\"year\"), got {autofit_action:?}"
    );

    // Execute Autofit on Year.
    r.state.update(r.cx, |st, cx| {
        st.run_menu_action(autofit_action, cx);
    });
    r.settle();

    let fitted_year = r.col_width("year");
    assert!(
        fitted_year < 200.0 && fitted_year >= 48.0,
        "autofit should shrink oversized Year column (420px -> {fitted_year}px)"
    );
    let stored_year = r
        .cx
        .read(|cx| r.state.read(cx).column_widths.get("year").copied())
        .expect("year width stored in AppState::column_widths");
    assert!((stored_year - fitted_year).abs() < 0.5);

    // Verify the autofit width was saved to prefs and survives reopening AppState.
    if let Some(prefs_file) = zn_ui_state::backend::prefs_path() {
        let raw = std::fs::read_to_string(&prefs_file)
            .unwrap_or_else(|e| panic!("prefs file not written at {prefs_file:?}: {e}"));
        let parsed: PersistedPrefs = serde_json::from_str(&raw).expect("valid prefs JSON");
        let saved_year = parsed
            .column_widths
            .get("year")
            .copied()
            .expect("year width persisted in prefs.json");
        assert!(
            (saved_year - fitted_year).abs() < 0.5,
            "persisted width ({saved_year}) must match autofit width ({fitted_year})"
        );
    }
    let reopened =
        AppState::open(Some(r.fixture.db_path_str().unwrap().to_owned()), false).expect("reopen");
    assert!(
        (reopened.column_widths.get("year").copied().unwrap_or(0.0) - fitted_year).abs() < 0.5,
        "reopened AppState must restore saved autofit width"
    );

    // Execute Autofit on the undersized DOI column and verify it widens to fit DOI strings.
    r.state.update(r.cx, |st, cx| {
        st.run_menu_action(MenuAction::AutofitColumn("DOI".into()), cx);
    });
    r.settle();
    let fitted_doi = r.col_width("DOI");
    assert!(
        fitted_doi > 100.0 && fitted_doi <= 640.0,
        "autofit should widen undersized DOI column (56px -> {fitted_doi}px)"
    );

    // Execute Autofit all columns and verify all widths remain valid.
    r.state.update(r.cx, |st, cx| {
        st.run_menu_action(MenuAction::AutofitAllColumns, cx);
    });
    r.settle();
    for (id, w) in r.cx.read(|cx| r.view.read(cx).table_column_widths()) {
        assert!(
            (48.0..=640.0).contains(&w),
            "autofit-all produced out-of-range width {w} for column {id}"
        );
    }
}

const RATING: &str = "plugin:cols@zinc.test:rating";

/// Registers a "Rating" column as a running plugin does.
fn register_rating_column(r: &mut Rig, show_in_picker: bool) -> zn_wasm_runtime::SharedExtendRegistry {
    let registry = r.cx.read(|cx| r.state.read(cx).plugin_extend_registry());
    registry
        .call(
            "cols@zinc.test",
            "register-column",
            &[serde_json::json!({
                "dataKey": "rating",
                "label": { "tag": "plain", "val": "Rating" },
                "sort": "number",
                "sortReverse": true,
                "showInPicker": show_in_picker,
                "width": 90,
            })],
            &|_| true,
        )
        .expect("known import")
        .expect("registered");
    r.settle();
    r.state
        .update(r.cx, |st, cx| st.poll_service_events(cx));
    r.settle();
    registry
}

/// The plugin's answer: `cell` gives the number for the item at a position of `keys`.
fn answer_rating(
    registry: &zn_wasm_runtime::SharedExtendRegistry,
    keys: &[String],
    cell: impl Fn(&str) -> usize,
) {
    let mut registry = registry.lock();
    for fetch in registry.request_column_values("cols@zinc.test", "rating", keys, 0) {
        let cells: Vec<_> = fetch
            .keys
            .iter()
            .map(|k| serde_json::json!({ "body": { "tag": "text", "val": cell(k).to_string() } }))
            .collect();
        registry.complete_fetch(&fetch, Ok(serde_json::json!(cells)), 0);
    }
}

fn item_keys(r: &Rig) -> Vec<String> {
    r.cx.read(|cx| r.state.read(cx).items.iter().map(|i| i.key.clone()).collect())
}

/// The List view has no columns. What a plugin adds can be shown there in the extra line, and sorted by.
#[gpui::test]
fn a_plugin_field_is_offered_for_the_cards_and_for_sorting(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.state.update(r.cx, |st, cx| {
        st.set_group_by(GroupBy::None, cx);
        st.set_view_mode(ViewMode::Cards, cx);
    });
    r.wait_for_full_load();
    r.settle();
    let registry = register_rating_column(&mut r, true);
    let sort_keys = |r: &Rig| r.cx.read(|cx| r.state.read(cx).more_sort_keys(&[]));
    assert!(!sort_keys(&r).iter().any(|key| key == RATING));

    // `settle` draws at a size of its own, and the click goes by the size of the window.
    r.cx.simulate_resize(size(px(1300.), px(820.)));
    r.state.update(r.cx, |st, cx| st.run_menu_action(MenuAction::ToggleCustomisePanel, cx));
    r.cx.run_until_parked();
    let chip: &'static str = format!("customise-ToggleCardField({RATING:?})").leak();
    let bounds = r.cx.debug_bounds(chip).expect("the panel offers the field of the plugin");
    r.cx.simulate_click(bounds.center(), Modifiers::default());
    r.cx.run_until_parked();
    answer_rating(&registry, &item_keys(&r), |_| 4);
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        assert!(st.card_view_config().extra_line);
        assert_eq!(st.shown_card_fields().collect::<Vec<_>>(), [RATING]);
    });
    assert!(sort_keys(&r).iter().any(|key| key == RATING));

    // The plugin is switched off: its field waits, and the cards have no empty line.
    r.state.update(r.cx, |st, _| st.plugins.columns.clear());
    assert!(!r.cx.read(|cx| r.state.read(cx).card_view_config().extra_line));
}

#[gpui::test]
fn a_plugin_column_is_chosen_in_the_column_menu_and_sorts_the_list(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.state.update(r.cx, |st, cx| st.set_group_by(GroupBy::None, cx));
    r.wait_for_full_load();
    r.settle();
    let shown_before = r.header_bounds().len();
    let registry = register_rating_column(&mut r, true);
    assert_eq!(r.header_bounds().len(), shown_before, "hidden until it is chosen");

    // The values differ from every order the database knows: position 7 * n modulo the number of items.
    let keys = item_keys(&r);
    let value = {
        let keys = keys.clone();
        move |key: &str| {
            let pos = keys.iter().position(|k| k == key).unwrap();
            pos * 7 % ITEMS / 2
        }
    };
    answer_rating(&registry, &keys, &value);

    let header = r.header_bounds()[1];
    r.cx.simulate_mouse_down(header.center(), MouseButton::Right, Modifiers::default());
    r.settle();
    let offered = r.cx.read(|cx| {
        let menu = r.state.read(cx).open_menu.as_ref().expect("column menu opened");
        menu.items.iter().find_map(|item| match item {
            PopupMenuItem::Action { label, checked, action, .. } if label == "Rating" => {
                Some((*checked, action.clone()))
            }
            _ => None,
        })
    });
    let (checked, action) = offered.expect("the menu lists the plugin's column");
    assert!(!checked);
    r.state.update(r.cx, |st, cx| st.run_menu_action(action, cx));
    r.settle();
    assert_eq!(r.header_bounds().len(), shown_before + 1);
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).plugin_cell_text(RATING, &keys[1])),
        value(&keys[1]).to_string()
    );

    // A click on the header: descending first, as the plugin asked.
    let header = *r.header_bounds().last().unwrap();
    r.cx.simulate_click(header.center(), Modifiers::default());
    r.wait_for_full_load();
    r.settle();
    let values: Vec<usize> = item_keys(&r).iter().map(|k| value(k)).collect();
    assert!(values.is_sorted_by(|a, b| a >= b), "{values:?}");
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        assert_eq!(st.sort_key_label(&st.sort_levels[0].key), "Rating");
        assert_eq!(st.sort_dir_label(&st.sort_levels[0]), "↓");
    });

    // Items with the same value keep the order of the next sort level.
    r.state.update(r.cx, |st, cx| {
        let mut levels = st.sort_levels[..1].to_vec();
        levels.push(zn_ui_state::SortLevel {
            key: "title".into(),
            dir: zn_ui_state::SortDir::Desc,
        });
        st.set_sort_levels(levels, cx);
    });
    r.wait_for_full_load();
    r.cx.read(|cx| {
        let items = &r.state.read(cx).items;
        assert_eq!(items.len(), ITEMS);
        assert!(items.windows(2).all(|w| {
            let (a, b) = (value(&w[0].key), value(&w[1].key));
            a > b || (a == b && w[0].title.to_lowercase() >= w[1].title.to_lowercase())
        }));
    });

    // New values move the rows without a new list load.
    registry
        .lock()
        .invalidate_columns("cols@zinc.test", Some("rating"), None);
    let top = keys[3].clone();
    answer_rating(&registry, &keys, |k| if k == top { 1000 } else { value(k) });
    r.state
        .update(r.cx, |st, cx| st.poll_service_events(cx));
    r.settle();
    assert_eq!(item_keys(&r)[0], top);

    // Without the plugin the column is gone and the list still loads.
    registry.clear_plugin("cols@zinc.test");
    r.state.update(r.cx, |st, cx| {
        st.poll_service_events(cx);
        st.reload_items_sync();
    });
    r.wait_for_full_load();
    r.settle();
    assert_eq!(r.header_bounds().len(), shown_before);
    assert_eq!(item_keys(&r).len(), ITEMS);
}

#[gpui::test]
fn a_plugin_column_that_the_menu_does_not_offer_is_always_shown(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let shown_before = r.header_bounds().len();
    let registry = register_rating_column(&mut r, false);
    assert_eq!(r.header_bounds().len(), shown_before + 1);
    registry.clear_plugin("cols@zinc.test");
    r.state
        .update(r.cx, |st, cx| st.poll_service_events(cx));
    r.settle();
    assert_eq!(r.header_bounds().len(), shown_before);
}

/// Installs a minimal manifest-only plugin into the isolated test host with the given capabilities.
fn install_test_plugin(r: &mut Rig, id: &str, capabilities: &[&str]) {
    install_plugin_in(&r.state, r.cx, &r.fixture.dir, id, capabilities);
}

pub(crate) fn install_plugin_in(
    state: &Entity<AppState>,
    cx: &mut VisualTestContext,
    folder: &std::path::Path,
    id: &str,
    capabilities: &[&str],
) {
    let dir = folder.join(format!("pkg-{id}"));
    let dist = dir.join("dist");
    std::fs::create_dir_all(&dist).expect("create test plugin dir");
    let manifest = serde_json::json!({
        "manifest_version": 1,
        "id": id,
        "name": id,
        "version": "1.0.0",
        "description": "Test plugin",
        "author": "Zinc Test",
        "license": "MIT",
        "zinc": { "api_version": "0.1" },
        "main": { "wasm": "dist/plugin.wasm", "world": "plugin", "language": "rust" },
        "activation_events": ["onStartup"],
        "permissions": { "capabilities": capabilities },
    });
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).expect("manifest");
    std::fs::write(dist.join("plugin.wasm"), b"\0asm\x01\0\0\0").expect("wasm");
    state
        .update(cx, |st, cx| st.install_plugin_from_path(&dir, cx))
        .expect("install test plugin");
}

#[gpui::test]
fn calls_for_an_earlier_sort_order_are_dropped(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.wait_for_full_load();
    install_test_plugin(&mut r, "cols@zinc.test", &["library.read"]);
    let registry = register_rating_column(&mut r, true);
    let keys = item_keys(&r);
    let to_ask = || {
        let mut registry = registry.lock();
        let calls = registry.request_column_values("cols@zinc.test", "rating", &keys, 0);
        calls.iter().for_each(|call| registry.drop_column_fetch(call));
        calls.iter().map(|call| call.keys.len()).sum::<usize>()
    };
    r.state.update(r.cx, |st, cx| {
        let by_title = st.sort_levels.clone();
        st.sort_levels = vec![zn_ui_state::SortLevel {
            key: RATING.into(),
            dir: zn_ui_state::SortDir::Desc,
        }];
        st.poll_service_events(cx);
        assert_eq!(to_ask(), 0, "every item was asked for");
        st.sort_levels = by_title;
        st.poll_service_events(cx);
        assert_eq!(to_ask(), ITEMS, "the calls that had not started were dropped");
    });
}

#[gpui::test]
fn a_plugin_without_library_read_is_not_asked_for_column_values(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.wait_for_full_load();
    install_test_plugin(&mut r, "cols@zinc.test", &[]);
    let registry = register_rating_column(&mut r, false);
    let keys = item_keys(&r);
    r.state.update(r.cx, |st, cx| {
        st.sort_levels = vec![zn_ui_state::SortLevel {
            key: RATING.into(),
            dir: zn_ui_state::SortDir::Desc,
        }];
        st.poll_service_events(cx);
    });
    let mut registry = registry.lock();
    let calls = registry.request_column_values("cols@zinc.test", "rating", &keys, 0);
    let pending: usize = calls.iter().map(|c| c.keys.len()).sum();
    assert_eq!(pending, ITEMS, "no item keys may be sent without library.read");
}

#[gpui::test]
fn a_plugin_column_sorts_inside_date_added_and_date_modified_groups(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let keys = item_keys(&r);
    // Give every item a distinct second inside one of two months so exact timestamp equality never holds.
    {
        use zn_base::traits::{SqlBackend, SqlValue};
        let db = r.fixture.open_db().expect("open temp db");
        for (idx, key) in keys.iter().enumerate() {
            let month = if idx % 2 == 0 { "2025-03" } else { "2025-04" };
            let day = (idx % 28) + 1;
            let sec = idx % 60;
            let ts = format!("{month}-{day:02}T10:00:{sec:02}Z");
            db.execute(
                "UPDATE items SET date_added = ?, date_modified = ?, data = json_set(data, '$.dateModified', ?) WHERE key = ?",
                &[
                    SqlValue::Text(ts.clone()),
                    SqlValue::Text(ts.clone()),
                    SqlValue::Text(ts),
                    SqlValue::Text(key.clone()),
                ],
            )
            .expect("update timestamps");
        }
    }
    let registry = register_rating_column(&mut r, true);
    let value = |key: &str| keys.iter().position(|k| k == key).unwrap() * 7 % ITEMS;
    answer_rating(&registry, &keys, value);

    for group_by in [GroupBy::DateAdded, GroupBy::DateModified] {
        r.state.update(r.cx, |st, cx| {
            st.set_group_by(group_by, cx);
        });
        r.wait_for_full_load();
        r.state.update(r.cx, |st, cx| {
            let mut levels = st.sort_levels[..1].to_vec();
            levels.push(zn_ui_state::SortLevel {
                key: RATING.into(),
                dir: zn_ui_state::SortDir::Asc,
            });
            st.set_sort_levels(levels, cx);
        });
        r.wait_for_full_load();
        r.settle();
        let months: Vec<String> = r.cx.read(|cx| {
            r.state
                .read(cx)
                .items
                .iter()
                .map(|i| {
                    let s = if group_by == GroupBy::DateAdded {
                        i.date_added.as_str()
                    } else {
                        i.fields
                            .as_ref()
                            .and_then(|f| f.get("dateModified"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                    };
                    s.chars().take(7).collect()
                })
                .collect()
        });
        let order = item_keys(&r);
        for i in 1..order.len() {
            if months[i] == months[i - 1] {
                assert!(
                    value(&order[i]) >= value(&order[i - 1]),
                    "{group_by:?}: item {} ({}) before {} ({}) inside month {}",
                    order[i - 1],
                    value(&order[i - 1]),
                    order[i],
                    value(&order[i]),
                    months[i]
                );
            }
        }
    }
}

#[gpui::test]
fn a_removed_plugin_column_is_hidden_from_the_sort_bar(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let registry = register_rating_column(&mut r, true);
    r.state.update(r.cx, |st, cx| {
        st.set_sort_levels(
            vec![
                zn_ui_state::SortLevel {
                    key: RATING.into(),
                    dir: zn_ui_state::SortDir::Desc,
                },
                zn_ui_state::SortLevel {
                    key: "title".into(),
                    dir: zn_ui_state::SortDir::Asc,
                },
            ],
            cx,
        );
        assert!(st.has_sort_column(RATING));
    });
    registry.clear_plugin("cols@zinc.test");
    r.state
        .update(r.cx, |st, cx| st.poll_service_events(cx));
    r.settle();
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        assert!(!st.has_sort_column(RATING));
        assert!(st.has_sort_column("title"));
    });
}

#[gpui::test]
fn a_plugin_column_sorts_inside_the_groups(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let registry = register_rating_column(&mut r, true);
    let keys = item_keys(&r);
    let value = |key: &str| keys.iter().position(|k| k == key).unwrap() * 7 % ITEMS;
    answer_rating(&registry, &keys, value);
    let years = |r: &Rig| -> Vec<Option<i64>> {
        r.cx.read(|cx| r.state.read(cx).items.iter().map(|i| i.year.map(i64::from)).collect())
    };
    let years_before = years(&r);
    r.state.update(r.cx, |st, cx| {
        let mut levels = st.sort_levels[..1].to_vec();
        levels.push(zn_ui_state::SortLevel {
            key: RATING.into(),
            dir: zn_ui_state::SortDir::Asc,
        });
        st.set_sort_levels(levels, cx);
    });
    r.wait_for_full_load();
    r.settle();
    assert_eq!(years(&r), years_before, "the groups stay as they are");
    let order = item_keys(&r);
    for i in 1..order.len() {
        if years_before[i] == years_before[i - 1] {
            assert!(value(&order[i]) >= value(&order[i - 1]));
        }
    }
}

/// The narrowest a column can be.
const NARROW: f32 = 48.;

#[gpui::test]
fn attachment_icons_are_in_one_line_whatever_their_number(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    r.state.update(r.cx, |st, cx| {
        st.set_group_by(GroupBy::None, cx);
        st.column_widths.insert("attachmentCount".into(), NARROW);
    });
    r.wait_for_full_load();
    r.state.update(r.cx, |st, cx| {
        for (row, count) in [1, 2, 88].into_iter().enumerate() {
            st.items[row].attachment_count = count;
        }
        cx.notify();
    });
    r.settle();
    r.redraw();

    let at = |r: &mut Rig, selector: &'static str| {
        r.cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not shown"))
    };
    let first = at(&mut r, "table-att-icon-0");
    let button = at(&mut r, "table-att-btn-0");
    for name in ["table-att-btn-1", "table-att-btn-2"] {
        assert_eq!(at(&mut r, name).size.width, button.size.width, "a click beside the icon selects the paper");
    }
    let icons = [("table-att-icon-0", "table-att-count-0"), ("table-att-icon-1", "table-att-count-1"), ("table-att-icon-2", "table-att-count-2")];
    for (icon, count) in icons {
        let (icon, count) = (at(&mut r, icon), at(&mut r, count));
        assert_eq!(icon.left(), first.left());
        assert!(count.left() >= icon.right());
        // The narrowest column still has room for two digits.
        assert!(count.right() <= icon.center().x + px(NARROW / 2.), "{count:?}");
    }
}
