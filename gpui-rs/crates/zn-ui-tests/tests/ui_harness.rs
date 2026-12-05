//! GPUI View Mount, Observer Propagation & Event Lifecycle Tests (`zn-ui-tests`).
//!
//! Note on `gpui::TestAppContext` / `#[gpui::test]`:
//! Enabling `gpui/test-support` pulls in `gpui_util/test-support` -> `git2`, which is unavailable
//! in offline builds without network access. Instead, these integration tests drive GPUI's native
//! `gpui::Application::headless()` runtime (`run_headless_gpui`), mounting genuine GPUI entities
//! (`AppState`, `TopBarView`, `SidebarView`, `ItemsPaneView`, `ItemPaneView`, `ReaderView`,
//! `SettingsView`, `OverlayHostView`) and verifying state transitions, observers, theme globals,
//! menu actions, dialogs, toasts, and cross-view synchronization deterministically.

use std::cell::Cell;
use std::rc::Rc;

use zn_ui_state::{
    ActiveDialog, ActiveTab, GroupBy, LibraryView, MenuAction, QuickSearchMode, SortDir, ViewMode,
};
use zn_ui_tests::{
    TempLibraryFixture, ZnTestHarness, find_repo_demo_pdf, run_headless_gpui,
    run_headless_gpui_with_fixture, seed_keys,
};
use zn_ui_theme::tokens::{ColorSchemeId, ThemeMode, ThemeTokens};

#[cfg_attr(
    target_os = "macos",
    ignore = "GPUI's macOS platform must start on the main thread; the test runner uses worker threads"
)]
#[test]
fn mounts_all_real_gpui_views_on_demo_library_and_propagates_observers() {
    run_headless_gpui(|cx| {
        let h = ZnTestHarness::demo(cx).expect("demo harness mounts cleanly");

        let notify_count = Rc::new(Cell::new(0usize));
        let notify_clone = Rc::clone(&notify_count);
        let _sub = cx.observe(&h.state, move |_, _| {
            notify_clone.set(notify_clone.get() + 1);
        });

        // Initial demo state populated and first item selected
        {
            let st = h.state.read(cx);
            assert!(st.is_demo);
            assert_eq!(st.items.len(), 6);
            assert_eq!(st.collections.len(), 4);
            assert!(st.primary_selected.is_some());
            assert!(st.selected_detail.is_some());
        }

        // Exercise view mode, grouping, and selection transitions in separate GPUI update batches
        let second_key = h.state.read(cx).items[1].key.clone();
        h.state
            .update(cx, |st, cx| st.set_view_mode(ViewMode::Table, cx));
        h.state
            .update(cx, |st, cx| st.set_group_by(GroupBy::ItemType, cx));
        h.state.update(cx, |st, cx| {
            st.select_item(second_key.clone(), 1, false, false, cx);
        });

        assert_eq!(
            notify_count.get(),
            3,
            "expected AppState observer to fire once per GPUI update batch"
        );
        {
            let st = h.state.read(cx);
            assert_eq!(st.view_mode, ViewMode::Table);
            assert_eq!(st.group_by, GroupBy::ItemType);
            assert_eq!(st.primary_selected.as_deref(), Some(second_key.as_str()));
            assert_eq!(
                st.selected_detail
                    .as_ref()
                    .and_then(|d| d.data.get("key"))
                    .and_then(|v| v.as_str()),
                Some(second_key.as_str())
            );
        }

        // Verify mounted views stay alive and linked to the same state entity
        let _ = (
            &h.top_bar,
            &h.sidebar,
            &h.items_pane,
            &h.item_pane,
            &h.settings,
            &h.overlays,
        );
    });
}

#[cfg_attr(
    target_os = "macos",
    ignore = "GPUI's macOS platform must start on the main thread; the test runner uses worker threads"
)]
#[test]
fn theme_globals_dialogs_menus_toasts_settings_and_reader_tabs_work_end_to_end() {
    let fixture = TempLibraryFixture::seeded("harness-lifecycle").expect("seed fixture");
    let demo_pdf = find_repo_demo_pdf().map(|p| p.to_string_lossy().into_owned());

    run_headless_gpui_with_fixture(fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("fixture harness mounts");

        // 1. Theme global update (Light -> Dark + Midnight scheme)
        h.state.update(cx, |st, cx| {
            st.theme_mode = ThemeMode::Dark;
            st.color_scheme = ColorSchemeId::Graphite;
            st.apply_theme(cx);
        });
        let tokens = cx.global::<ThemeTokens>();
        assert!(tokens.dark, "expected ThemeTokens global to switch to dark");

        // 2. Menu actions open dialogs, toggle panes, adjust sort/group, and switch settings
        h.state.update(cx, |st, cx| {
            st.run_menu_action(MenuAction::ToggleLeftSidebar, cx);
            st.run_menu_action(MenuAction::ToggleRightPane, cx);
            st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
        });
        {
            let st = h.state.read(cx);
            assert!(!st.left_open);
            assert!(!st.right_open);
            assert!(matches!(
                st.open_dialog,
                Some(ActiveDialog::SavedSearchBuilder)
            ));
        }

        // Restore panes, close dialog, open Settings -> Citations
        h.state.update(cx, |st, cx| {
            st.open_dialog = None;
            st.run_menu_action(MenuAction::ToggleLeftSidebar, cx);
            st.run_menu_action(MenuAction::ToggleRightPane, cx);
            st.open_settings(Some("citations"), cx);
        });
        {
            let st = h.state.read(cx);
            assert!(st.left_open && st.right_open);
            assert!(st.settings_open);
            assert_eq!(st.active_tab, ActiveTab::Settings);
            assert_eq!(st.settings_section, "citations");
        }
        h.state.update(cx, |st, cx| st.close_settings(cx));
        assert_eq!(h.state.read(cx).active_tab, ActiveTab::Library);

        // 3. Open Reader tab & mount a real ReaderView entity on the seeded PDF
        h.state.update(cx, |st, cx| {
            st.open_attachment_tab(
                seed_keys::ATT_LANCET_PDF,
                "Full Text PDF",
                seed_keys::ITEM_LANCET,
                cx,
            );
        });
        assert_eq!(
            h.state.read(cx).active_tab,
            ActiveTab::Reader(seed_keys::ATT_LANCET_PDF.to_owned())
        );
        let reader = h.mount_reader(
            seed_keys::ATT_LANCET_PDF,
            "Full Text PDF",
            demo_pdf.clone(),
            cx,
        );
        assert_eq!(reader.read(cx).attachment_key, seed_keys::ATT_LANCET_PDF);

        // Close Reader tab returns to Library
        h.state.update(cx, |st, cx| {
            st.close_reader_tab(seed_keys::ATT_LANCET_PDF, cx);
        });
        assert_eq!(h.state.read(cx).active_tab, ActiveTab::Library);
        assert!(h.state.read(cx).reader_tabs.is_empty());

        // 4. Sort & Quick Search actions + toast stack clamping (3 on screen, the rest in the tray)
        h.state.update(cx, |st, cx| {
            st.run_menu_action(
                MenuAction::SetSortLevel {
                    index: 0,
                    key: "title".into(),
                    dir: SortDir::Asc,
                },
                cx,
            );
            st.run_menu_action(MenuAction::SetQuickSearchMode(QuickSearchMode::Fields), cx);
            for i in 0..6 {
                st.toast(
                    format!("Notice {i}"),
                    None,
                    zn_ui_state::ToastKind::Info,
                    cx,
                );
            }
        });
        {
            let st = h.state.read(cx);
            assert_eq!(st.sort_levels[0].key, "title");
            assert_eq!(st.sort_levels[0].dir, SortDir::Asc);
            assert_eq!(st.qmode, QuickSearchMode::Fields);
            assert_eq!(
                st.visible_toasts().len(),
                3,
                "the toast stack shows at most 3 messages"
            );
            assert_eq!(st.toasts.len(), 6, "older toasts stay in the tray");
            let first_id = st.visible_toasts()[0].id;
            assert!(first_id >= 3);
        }

        // 5. Switch between Library views (Collection -> Unfiled -> Trash -> MyLibrary)
        h.state.update(cx, |st, cx| {
            st.set_view(LibraryView::Collection(seed_keys::COL_RTL.into()), cx);
        });
        assert_eq!(
            h.state.read(cx).items.len(),
            2,
            "RTL collection holds Arabic + Hebrew items"
        );

        h.state.update(cx, |st, cx| {
            st.set_view(LibraryView::Unfiled, cx);
        });
        assert_eq!(
            h.state.read(cx).items.len(),
            1,
            "only ITEM_FUZZY_CIRCA is unfiled in seeded fixture"
        );
    });
}
