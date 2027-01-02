//! Every UI test in one program, so the suite builds and links once instead of once per file
//! (each link pulls in the whole app; with the release profile's link-time optimisation that
//! took ~17 CPU-minutes per file). Run one file's tests by its module name:
//!   cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test ui table_columns::
//! Use the dev profile while iterating (incremental, no link-time optimisation); `--release` only
//! for the final check before a push.
//! `fuzz_rust` stays its own program (see Cargo.toml).

mod add_identifier;
mod add_items_full;
mod advanced_search_ux;
mod ai_chat;
mod annotation_sync;
mod attach_file;
mod attachment_files;
mod attachment_previews;
mod attachments_and_loading;
mod bbt_app;
mod child_menu;
mod citation_manager;
mod cite_search;
mod cite_preview;
mod citeproc_js_install_ui;
mod connectors_and_wasm;
mod creator_editing;
mod copy_to_library;
mod dec_dialogs_reader_ui;
mod dec_settings_integrations;
mod delete_attachment;
mod document_format_plugin;
mod drop_files;
mod drop_on_attachments;
mod duplicate_parent_pane;
mod duplicates_merge;
mod end_to_end_workflows;
mod export_full;
mod file_patterns_ui;
mod filter_selection;
mod first_run_backup;
mod first_run_wizard_ui;
mod fulltext_attach;
mod fulltext_index;
mod fulltext_proxy;
mod grouped_list_full_library;
mod headless_visual_showcase;
mod import_wiring_ui;
mod item_layout_overflow;
mod item_list_and_scroll_ui;
mod item_pane_fields;
mod item_pane_header;
mod item_pane_sections;
mod item_section_panels;
mod keyboard_shortcuts;
mod library_backups;
mod library_permission;
mod list_accessibility;
mod list_scrollbar;
mod live_bib_ui;
mod menus_extra;
mod native_notes;
mod new_features_random_ui;
mod note_child_open;
mod notifications;
mod open_snapshot;
mod overscroll;
mod pane_drawing;
mod panel_borders;
mod panel_corners;
mod parity_dialogs_ui;
mod pdf_app;
mod pdf_citation_jump;
mod plugin_events;
mod plugin_host_ui;
mod press_clicks;
mod open_tabs_restored;
mod quick_search_typing;
mod read_aloud_ui;
mod reader_annotations;
mod reader_appearance_ui;
mod reader_demo_blocks;
mod reader_find_ui;
mod reader_link_preview;
mod reader_navigation_history;
mod reader_outline_jump;
mod reader_sidebar_merged;
mod reader_tools_ui;
mod reader_zoom_and_thumbs_ui;
mod reading_view_interactions;
mod recognise_text_ui;
mod reference_updates;
mod retrieve_pdf_metadata;
mod review_checklist;
mod scenarios;
mod settings_persistence;
mod shortcut_editing;
mod sidebar_sections;
mod stateful_ui_fuzz;
mod style_preview;
mod sync_account;
mod table_columns;
mod tabs_and_new_tab;
mod tag_columns;
mod tag_display_automatic;
mod tag_filter_bar;
mod trash_files;
mod ui_harness;
mod ui_i18n;
mod universal_cite_scanner_ui;
mod watched_folders_ui;
mod webview_open_reentrancy;
mod whats_new_ui;
mod window_chrome_ui;
mod zotero_local_sync;
mod zinc_links;

/// Run a test body with a genuine `&mut gpui::App` backed by `#[gpui::test]`'s `TestAppContext`,
/// serialized via [`zn_test_fixtures::EnvIsolationGuard`].
///
/// Unlike `gpui_platform::headless().run(...)`, `TestAppContext` runs on GPUI's pure-Rust
/// `TestPlatform` + `TestDispatcher` on any worker thread, so tests run identically on macOS,
/// Linux, and Windows without AppKit main-thread restrictions. Borrowing `cx.app.borrow_mut()`
/// directly keeps `pending_updates == 0` so each `entity.update(cx, ...)` flushes observers
/// immediately, matching `Application::run` semantics.
pub(crate) fn run_test_app<R>(
    cx: &mut gpui::TestAppContext,
    f: impl FnOnce(&mut gpui::App) -> R,
) -> R {
    let _guard = zn_test_fixtures::EnvIsolationGuard::enter(None);
    cx.set_global(zn_ui_theme::ThemeTokens::default());
    let result = {
        let mut app = cx.app.borrow_mut();
        f(&mut *app)
    };
    cx.update(|_| {});
    cx.run_until_parked();
    result
}

/// Run a test body with an isolated [`zn_test_fixtures::TempLibraryFixture`] and a genuine
/// `&mut gpui::App` backed by `#[gpui::test]`'s `TestAppContext`.
pub(crate) fn run_test_app_with_fixture<R>(
    cx: &mut gpui::TestAppContext,
    fixture: zn_test_fixtures::TempLibraryFixture,
    f: impl FnOnce(&zn_test_fixtures::TempLibraryFixture, &mut gpui::App) -> R,
) -> R {
    let _guard = zn_test_fixtures::EnvIsolationGuard::enter(Some(&fixture));
    cx.set_global(zn_ui_theme::ThemeTokens::default());
    let result = {
        let mut app = cx.app.borrow_mut();
        f(&fixture, &mut *app)
    };
    cx.update(|_| {});
    cx.run_until_parked();
    result
}
