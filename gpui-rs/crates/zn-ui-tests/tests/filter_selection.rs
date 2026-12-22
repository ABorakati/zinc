//! Filtering and searching never leave a hidden item selected, so Delete cannot trash it.

use gpui::TestAppContext;
use zn_ui_state::QuickSearchMode;
use zn_test_fixtures::{TempLibraryFixture, seed_keys};
use zn_ui_tests::ZnTestHarness;

#[gpui::test]
fn a_search_that_hides_the_selected_paper_clears_the_selection_and_trash_skips_it(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::seeded("filter-selection").expect("seed fixture");
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open temp sqlite library");
        let key = seed_keys::ITEM_NEJM.to_owned();
        let total = h.state.read(cx).items.len();
        assert!(total > 1);

        let index = h
            .state
            .read(cx)
            .items
            .iter()
            .position(|item| item.key == key)
            .expect("the paper is listed");
        h.state.update(cx, |st, cx| {
            st.select_item(key.clone(), index, false, false, cx);
        });
        assert_eq!(h.state.read(cx).delete_target_keys(), vec![key.clone()]);

        // A search that matches nothing hides the paper: the selection goes with it.
        h.state.update(cx, |st, cx| {
            st.set_qmode(QuickSearchMode::TitleCreatorYear, cx);
            st.set_filter_query("no paper has this text".into(), cx);
        });
        {
            let st = h.state.read(cx);
            assert!(st.items.is_empty());
            assert!(st.selected_keys.is_empty(), "{:?}", st.selected_keys);
            assert_eq!(st.primary_selected, None);
            assert!(st.selected_detail.is_none());
            assert!(st.delete_target_keys().is_empty());
        }

        // Even a stale selection (the hidden paper put back) is never a delete target.
        h.state.update(cx, |st, cx| {
            st.selected_keys = vec![key.clone()];
            st.primary_selected = Some(key.clone());
            assert!(st.delete_target_keys().is_empty());
            let targets = st.delete_target_keys();
            st.confirm_move_to_trash(targets, cx);
            assert!(st.open_dialog.is_none());
        });

        // Clearing the search lists every paper again, the hidden one still in the library.
        h.state
            .update(cx, |st, cx| st.set_filter_query(String::new(), cx));
        let st = h.state.read(cx);
        assert_eq!(st.items.len(), total);
        assert!(st.items.iter().any(|item| item.key == key));
    });
}

#[gpui::test]
fn a_search_that_still_matches_the_selected_paper_keeps_it_selected(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("filter-selection-keep").expect("seed fixture");
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open temp sqlite library");
        let key = seed_keys::ITEM_LANCET.to_owned();
        let index = h
            .state
            .read(cx)
            .items
            .iter()
            .position(|item| item.key == key)
            .expect("the paper is listed");
        h.state.update(cx, |st, cx| {
            st.select_item(key.clone(), index, false, false, cx);
            st.set_qmode(QuickSearchMode::TitleCreatorYear, cx);
            st.set_filter_query("Patel".into(), cx);
        });
        let st = h.state.read(cx);
        assert!(st.items.iter().any(|item| item.key == key));
        assert_eq!(st.selected_keys, vec![key.clone()]);
        assert_eq!(st.primary_selected.as_deref(), Some(key.as_str()));
        assert_eq!(st.delete_target_keys(), vec![key]);
    });
}
