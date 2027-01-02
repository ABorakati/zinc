//! Headless GPUI tests for the updated Advanced Search UX:
//! - Advanced Search lives in the search dropdown (`quick_search_mode_menu`), not the wrench
//!   (`tools_menu`) menu.
//! - Running an Advanced Search applies an ad-hoc filter without saving a Saved Search to the
//!   sidebar or leaving the current view.
//! - Active search parameters (quick search, ad-hoc advanced search conditions & options, saved
//!   search conditions, and tags) are clearly displayed in the bar underneath the search box and
//!   can be edited, toggled, saved, or dismissed individually.

use gpui::{
    AppContext as _, Context, Entity, IntoElement, Modifiers, ParentElement, Render, Styled,
    TestAppContext, VisualTestContext, Window, div, point, px, size,
};
use zn_ui_chrome::OverlayHostView;
use zn_ui_list::{ItemsPaneView, quick_search_mode_menu, tools_menu};
use zn_ui_state::backend::saved_search_full::format_condition_summary;
use zn_ui_state::{
    ActiveDialog, AppState, Collection, GroupBy, LibraryView, MenuAction, PopupMenuItem,
    QuickSearchMode, SavedSearchCondition, SavedSearchOptions,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};

struct ListWithOverlays {
    list: Entity<ItemsPaneView>,
    overlays: Entity<OverlayHostView>,
}

impl Render for ListWithOverlays {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .child(self.list.clone())
            .child(self.overlays.clone())
    }
}

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ListWithOverlays>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_rig<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::seeded(label).expect("seeded fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.group_by = GroupBy::None;
    app.reload_all_sync();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let st_c = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| {
        let list = cx.new(|cx| ItemsPaneView::new(st_c.clone(), cx));
        let overlays = cx.new(|cx| OverlayHostView::new(st_c, cx));
        ListWithOverlays { list, overlays }
    });
    Rig {
        cx: vcx,
        view,
        state,
        _fixture: fixture,
        _env: env,
    }
}

impl Rig<'_> {
    fn draw(&mut self, width: f32, height: f32) {
        self.cx.simulate_resize(size(px(width), px(height)));
        self.cx.run_until_parked();
        for _ in 0..2 {
            let v = self.view.clone();
            self.cx.draw(
                point(px(0.), px(0.)),
                size(px(width), px(height)),
                move |_, _| v.into_element(),
            );
            self.cx.run_until_parked();
        }
    }
}

fn cond(field: &str, operator: &str, value: &str) -> SavedSearchCondition {
    SavedSearchCondition {
        field: field.to_owned(),
        operator: operator.to_owned(),
        value: value.to_owned(),
    }
}

#[test]
fn advanced_search_is_in_search_dropdown_and_not_in_wrench_tools_menu() {
    let fixture = TempLibraryFixture::seeded("adv-menu-placement").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.reload_all_sync();

    // Wrench / spanner tools menu must NOT contain Advanced Search.
    let wrench_items = tools_menu(&app);
    assert!(
        !wrench_items.iter().any(|item| matches!(
            item,
            PopupMenuItem::Action {
                action: MenuAction::OpenSavedSearchBuilder,
                ..
            }
        )),
        "Advanced Search should be removed from the wrench tools_menu"
    );

    // Search dropdown MUST contain all quick search modes plus Advanced Search.
    let search_items = quick_search_mode_menu(&app);
    assert!(
        search_items.iter().any(|item| matches!(
            item,
            PopupMenuItem::Action {
                label,
                action: MenuAction::OpenSavedSearchBuilder,
                checked: false,
                ..
            } if label == "Advanced Search…"
        )),
        "Advanced Search… must appear in the search dropdown menu"
    );
    assert!(
        !search_items.iter().any(|item| matches!(
            item,
            PopupMenuItem::Action {
                action: MenuAction::ClearAdvancedSearch,
                ..
            }
        )),
        "Clear Advanced Search should only appear when an advanced search is active"
    );

    // Once an ad-hoc advanced search is active, the dropdown marks it active and offers Clear.
    app.active_advanced_search = Some(zn_ui_state::ActiveAdvancedSearch {
        match_all: true,
        conditions: vec![cond("title", "contains", "foundation")],
        options: SavedSearchOptions::default(),
    });
    let active_items = quick_search_mode_menu(&app);
    assert!(
        active_items.iter().any(|item| matches!(
            item,
            PopupMenuItem::Action {
                action: MenuAction::OpenSavedSearchBuilder,
                checked: true,
                ..
            }
        )),
        "Advanced Search… should show checked while active"
    );
    assert!(
        active_items.iter().any(|item| matches!(
            item,
            PopupMenuItem::Action {
                action: MenuAction::ClearAdvancedSearch,
                ..
            }
        )),
        "Clear Advanced Search should appear in dropdown while active"
    );
}

#[test]
fn condition_summary_formats_plain_language_labels() {
    let cols = vec![Collection {
        key: "COL00001".to_owned(),
        name: "Radiology".to_owned(),
        parent_key: None,
        library_id: Some(1),
        item_count: 3,
    }];
    assert_eq!(
        format_condition_summary(&cond("title", "contains", "foundation"), &cols),
        "Title contains \"foundation\""
    );
    assert_eq!(
        format_condition_summary(&cond("collection", "is", "COL00001"), &cols),
        "Collection is Radiology"
    );
    assert_eq!(
        format_condition_summary(&cond("itemType", "is", "book"), &cols),
        "Item Type is Book"
    );
    assert_eq!(
        format_condition_summary(&cond("attachmentFileType", "is", "pdf"), &cols),
        "Attachment File Type is PDF"
    );
    assert_eq!(
        format_condition_summary(&cond("dateAdded", "isInTheLast", "1 days"), &cols),
        "Date Added is in the last 1 day"
    );
    assert_eq!(
        format_condition_summary(&cond("dateAdded", "isInTheLast", "7 days"), &cols),
        "Date Added is in the last 7 days"
    );
    assert_eq!(format_condition_summary(&cond("DOI", "isEmpty", ""), &cols), "DOI is empty");
}

#[gpui::test]
fn is_empty_finds_items_without_a_value(cx: &mut TestAppContext) {
    let mut r = open_rig(cx, "adv-is-empty");
    let options = SavedSearchOptions::default();
    let all = r.cx.read(|cx| r.state.read(cx).total_items);
    // The number of items found by these conditions in the preview, in the list and as a saved search.
    let found = |r: &mut Rig, conditions: &[SavedSearchCondition]| {
        r.state.update(r.cx, |st, cx| {
            // Saving the last search has opened it.
            st.view = LibraryView::MyLibrary;
            st.run_saved_search_now(true, conditions.to_vec(), options, cx);
        });
        r.cx.run_until_parked();
        r.state.update(r.cx, |st, cx| {
            let shown = st.total_items;
            assert_eq!(st.preview_saved_search(true, conditions, options, 100).total, shown);
            st.clear_advanced_search(cx);
            st.save_saved_search_with_options(None, "Saved", true, conditions.to_vec(), options, cx);
            st.reload_all_sync();
            let LibraryView::SavedSearch(key) = st.view.clone() else { panic!("not opened") };
            assert_eq!(st.saved_search_def(&key).expect("in the database").conditions, conditions);
            assert_eq!(st.total_items, shown);
            shown
        })
    };
    let (empty, title) = (cond("DOI", "isEmpty", ""), cond("title", "contains", "a"));
    let without = found(&mut r, std::slice::from_ref(&empty));
    let with = found(&mut r, &[cond("DOI", "isNotEmpty", "")]);
    assert!(without > 0 && with > 0 && without + with == all, "{without} and {with} of {all}");
    let titled = found(&mut r, std::slice::from_ref(&title));
    assert!(found(&mut r, &[title, empty]) < titled, "together with another condition");
}

#[gpui::test]
fn run_advanced_search_without_saving_and_show_interactive_filter_bar(cx: &mut TestAppContext) {
    let mut r = open_rig(cx, "adv-run-without-save");
    r.draw(980.0, 720.0);

    // Initially no search filter bar is rendered.
    assert!(
        r.cx.debug_bounds("search-filter-bar").is_none(),
        "search-filter-bar hidden when no search or filter is active"
    );

    let initial_saved_count = r.cx.read(|cx| r.state.read(cx).saved_searches.len());
    let initial_item_count = r.cx.read(|cx| r.state.read(cx).total_items);
    assert!(initial_item_count > 2);

    // Run an ad-hoc advanced search with two conditions and an option flag.
    r.state.update(r.cx, |st, cx| {
        st.run_saved_search_now(
            true,
            vec![
                cond("title", "contains", "foundation"),
                cond("creator", "contains", "Patel"),
            ],
            SavedSearchOptions {
                include_trash: true,
                ..Default::default()
            },
            cx,
        );
    });
    r.draw(980.0, 720.0);

    // Must NOT have saved a Saved Search or switched away from MyLibrary.
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        assert_eq!(
            st.saved_searches.len(),
            initial_saved_count,
            "running advanced search must not create a Saved Search in the sidebar"
        );
        assert_eq!(
            st.view,
            LibraryView::MyLibrary,
            "running advanced search keeps the active library view"
        );
        assert!(st.active_advanced_search.is_some());
        assert!(
            st.total_items < initial_item_count,
            "items list must be filtered by the ad-hoc advanced search"
        );
    });

    // The bar underneath shows Match mode, both condition chips, option chip, Edit, Save…, Clear.
    assert!(r.cx.debug_bounds("search-filter-bar").is_some());
    assert!(r.cx.debug_bounds("adv-filter-match-mode").is_some());
    assert!(r.cx.debug_bounds("adv-filter-chip-0").is_some());
    assert!(r.cx.debug_bounds("adv-filter-chip-1").is_some());
    assert!(r.cx.debug_bounds("adv-filter-opt-0").is_some());
    assert!(r.cx.debug_bounds("adv-filter-edit").is_some());
    assert!(r.cx.debug_bounds("adv-filter-save").is_some());
    assert!(r.cx.debug_bounds("search-filter-clear").is_some());

    // Clicking "Match all" flips to Match any live.
    let mode_btn = r.cx.debug_bounds("adv-filter-match-mode").unwrap();
    r.cx.simulate_click(mode_btn.center(), Modifiers::default());
    r.draw(980.0, 720.0);
    assert!(
        !r.cx
            .read(|cx| r.state.read(cx).active_advanced_search.as_ref().unwrap().match_all)
    );

    // Dismissing the option chip turns off include_trash.
    let opt_rm = r.cx.debug_bounds("adv-filter-opt-remove-0").unwrap();
    r.cx.simulate_click(opt_rm.center(), Modifiers::default());
    r.draw(980.0, 720.0);
    assert!(
        !r.cx.read(|cx| {
            r.state
                .read(cx)
                .active_advanced_search
                .as_ref()
                .unwrap()
                .options
                .include_trash
        })
    );
    assert!(r.cx.debug_bounds("adv-filter-opt-0").is_none());

    // Dismissing the first condition removes only condition 0 and hides the match-mode chip.
    let rm0 = r.cx.debug_bounds("adv-filter-chip-remove-0").unwrap();
    r.cx.simulate_click(rm0.center(), Modifiers::default());
    r.draw(980.0, 720.0);
    r.cx.read(|cx| {
        let adv = r.state.read(cx).active_advanced_search.as_ref().unwrap();
        assert_eq!(adv.conditions.len(), 1);
        assert_eq!(adv.conditions[0].field, "creator");
    });
    assert!(r.cx.debug_bounds("adv-filter-match-mode").is_none());
    assert!(r.cx.debug_bounds("adv-filter-chip-1").is_none());

    // Clicking Save… opens the Advanced Search dialog with Save / Name expanded.
    let save_btn = r.cx.debug_bounds("adv-filter-save").unwrap();
    r.cx.simulate_click(save_btn.center(), Modifiers::default());
    r.draw(980.0, 720.0);
    assert!(matches!(
        r.cx.read(|cx| r.state.read(cx).open_dialog.clone()),
        Some(ActiveDialog::SavedSearchBuilder)
    ));
    assert!(r.cx.debug_bounds("dialog-ss-create").is_some());
    assert!(r.cx.debug_bounds("dialog-ss-run").is_some());

    // Close dialog, then click Clear on the filter bar.
    r.state.update(r.cx, |st, cx| {
        st.open_dialog = None;
        cx.notify();
    });
    r.draw(980.0, 720.0);
    let clear_btn = r.cx.debug_bounds("search-filter-clear").unwrap();
    r.cx.simulate_click(clear_btn.center(), Modifiers::default());
    r.draw(980.0, 720.0);
    assert!(r.cx.read(|cx| r.state.read(cx).active_advanced_search.is_none()));
    assert!(r.cx.debug_bounds("search-filter-bar").is_none());
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).total_items),
        initial_item_count
    );
}

#[gpui::test]
fn advanced_search_dialog_defaults_to_run_without_save_name_box(cx: &mut TestAppContext) {
    let mut r = open_rig(cx, "adv-dialog-run-first");
    r.state.update(r.cx, |st, cx| {
        st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
    });
    r.draw(980.0, 720.0);

    // Run-first mode: Search primary button and Save Search… toggle; no Save Search submit yet.
    assert!(r.cx.debug_bounds("dialog-ss-run").is_some());
    assert!(r.cx.debug_bounds("dialog-ss-save-toggle").is_some());
    assert!(r.cx.debug_bounds("dialog-ss-create").is_none());

    // Clicking Save Search… reveals the Save Search submit button (and Name box).
    let toggle = r.cx.debug_bounds("dialog-ss-save-toggle").unwrap();
    r.cx.simulate_click(toggle.center(), Modifiers::default());
    r.draw(980.0, 720.0);
    assert!(r.cx.debug_bounds("dialog-ss-create").is_some());
    assert!(r.cx.debug_bounds("dialog-ss-run").is_some());
}

#[gpui::test]
fn quick_search_and_saved_search_and_tags_all_render_in_filter_bars(cx: &mut TestAppContext) {
    let mut r = open_rig(cx, "adv-quick-saved-tags");

    // 1. Quick search shows a removable chip in search-filter-bar.
    r.state.update(r.cx, |st, cx| {
        st.set_qmode(QuickSearchMode::Fields, cx);
        st.set_filter_query("foundation".to_owned(), cx);
    });
    r.draw(980.0, 720.0);
    assert!(r.cx.debug_bounds("search-filter-bar").is_some());
    assert!(r.cx.debug_bounds("quick-search-filter-chip").is_some());
    assert!(r.cx.debug_bounds("tag-filter-bar").is_none());

    // 2. Adding a tag shows both search-filter-bar and tag-filter-bar together.
    r.state.update(r.cx, |st, cx| {
        st.toggle_tag_filter("rtl", cx);
    });
    r.draw(980.0, 720.0);
    assert!(r.cx.debug_bounds("search-filter-bar").is_some());
    assert!(r.cx.debug_bounds("tag-filter-bar").is_some());

    // Dismissing quick search chip leaves tag-filter-bar intact.
    let rm_q = r.cx.debug_bounds("quick-search-filter-remove").unwrap();
    r.cx.simulate_click(rm_q.center(), Modifiers::default());
    r.draw(980.0, 720.0);
    assert!(r.cx.read(|cx| r.state.read(cx).filter_query.is_empty()));
    assert!(r.cx.debug_bounds("search-filter-bar").is_none());
    assert!(r.cx.debug_bounds("tag-filter-bar").is_some());

    // 3. Viewing a Saved Search shows its conditions and Edit button in search-filter-bar.
    r.state.update(r.cx, |st, cx| {
        st.clear_tag_filter(cx);
        st.searches_section_open = false;
        st.save_saved_search_with_options(
            None,
            "RTL Papers",
            true,
            vec![cond("collection", "is", seed_keys::COL_RTL)],
            SavedSearchOptions::default(),
            cx,
        );
    });
    r.draw(980.0, 720.0);
    assert!(r.cx.read(|cx| r.state.read(cx).searches_section_open), "the sidebar shows the new search");
    assert!(r.cx.debug_bounds("search-filter-bar").is_some());
    assert!(r.cx.debug_bounds("saved-search-chip-0").is_some());
    assert!(r.cx.debug_bounds("saved-search-edit").is_some());

    // Clicking Edit opens EditSavedSearch for that saved search.
    let edit_btn = r.cx.debug_bounds("saved-search-edit").unwrap();
    r.cx.simulate_click(edit_btn.center(), Modifiers::default());
    r.draw(980.0, 720.0);
    assert!(matches!(
        r.cx.read(|cx| r.state.read(cx).open_dialog.clone()),
        Some(ActiveDialog::EditSavedSearch { .. })
    ));
}
