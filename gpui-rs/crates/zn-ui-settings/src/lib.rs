mod about_section;
mod bbt_section;
mod controls;
mod extractors_section;
#[cfg(not(target_arch = "wasm32"))]
mod file_patterns_section;
#[cfg(not(target_arch = "wasm32"))]
mod fulltext_section;
#[cfg(not(target_arch = "wasm32"))]
mod fulltext_sources_section;
mod item_menu_section;
mod locate_section;
mod mcp_section;
mod plugin_tools_section;
mod read_aloud_section;
mod sections;
mod sync_section;
mod update_section;
mod view;
#[cfg(not(target_arch = "wasm32"))]
mod watched_folders_section;
#[cfg(not(target_arch = "wasm32"))]
mod zotero_local_section;
mod zotero_port_section;

#[cfg(not(target_arch = "wasm32"))]
pub use mcp_section::zinc_is_set_up_in_another_app;
pub use sections::{
    ALL_SHORTCUTS, SectionId, SettingMeta, ShortcutEntry, matching_settings_for_section,
    query_tokens, section_match_count,
};
pub use view::SettingsView;
