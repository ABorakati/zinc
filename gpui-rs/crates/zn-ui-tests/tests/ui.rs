//! Every UI test in one program, so the suite builds and links once instead of once per file
//! (each link pulls in the whole app; with the release profile's link-time optimisation that
//! took ~17 CPU-minutes per file). Run one file's tests by its module name:
//!   cargo test --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test ui table_columns::
//! `fuzz_rust` stays its own program (see Cargo.toml).

mod attachment_previews;
mod attachments_and_loading;
mod cite_preview;
mod connectors_and_wasm;
mod creator_editing;
mod end_to_end_workflows;
mod grouped_list_full_library;
mod item_pane_header;
mod item_pane_sections;
mod item_section_panels;
mod list_scrollbar;
mod native_notes;
mod open_snapshot;
mod panel_borders;
mod panel_corners;
mod pdf_citation_jump;
mod reader_navigation_history;
mod reading_view_interactions;
mod scenarios;
mod shortcut_editing;
mod table_columns;
mod ui_harness;
mod webview_open_reentrancy;
mod word_integration_coverage;
mod reader_sidebar_merged;
mod reader_outline_jump;
mod retrieve_pdf_metadata;
