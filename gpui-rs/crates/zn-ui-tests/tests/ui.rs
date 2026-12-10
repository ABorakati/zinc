//! Every UI test in one program, so the suite builds and links once instead of once per file
//! (each link pulls in the whole app; with the release profile's link-time optimisation that
//! took ~17 CPU-minutes per file). Run one file's tests by its module name:
//!   cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test ui table_columns::
//! Use the dev profile while iterating (incremental, no link-time optimisation); `--release` only
//! for the final check before a push.
//! `fuzz_rust` stays its own program (see Cargo.toml).

mod add_identifier;
mod add_items_full;
mod attachment_files;
mod attachment_previews;
mod attachments_and_loading;
mod bbt_app;
mod cite_preview;
mod citeproc_js_install_ui;
mod connectors_and_wasm;
mod creator_editing;
mod dec_dialogs_reader_ui;
mod dec_settings_integrations;
mod drop_files;
mod duplicate_parent_pane;
mod duplicates_merge;
mod end_to_end_workflows;
mod export_full;
mod first_run_backup;
mod first_run_wizard_ui;
mod fulltext_attach;
mod fulltext_index;
mod fulltext_proxy;
mod grouped_list_full_library;
mod import_wiring_ui;
mod item_layout_overflow;
mod item_list_and_scroll_ui;
mod item_pane_fields;
mod item_pane_header;
mod item_pane_sections;
mod item_section_panels;
mod list_scrollbar;
mod menus_extra;
mod native_notes;
mod note_child_open;
mod notifications;
mod plugin_host_ui;
mod open_snapshot;
mod overscroll;
mod panel_borders;
mod panel_corners;
mod parity_dialogs_ui;
mod pdf_citation_jump;
mod plugin_events;
mod plugin_permissions;
mod quick_search_typing;
mod reader_controls;
mod reader_link_preview;
mod reader_navigation_history;
mod reader_outline_jump;
mod reader_annotations;
mod reader_sidebar_merged;
mod reading_view_interactions;
mod reference_updates;
mod retrieve_pdf_metadata;
mod saved_search_full;
mod scenarios;
mod settings_persistence;
mod shortcut_editing;
mod style_preview;
mod sync_account;
mod table_columns;
mod tag_display_automatic;
mod tag_filter_bar;
mod trash_files;
mod ui_harness;
mod universal_cite_scanner_ui;
mod watched_folders_ui;
mod web_sync;
mod webview_open_reentrancy;
mod word_integration_coverage;
mod zotero_local_sync;
