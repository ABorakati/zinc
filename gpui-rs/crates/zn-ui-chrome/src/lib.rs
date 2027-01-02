pub mod doc_scanner_dialog;
pub mod duplicates_merge_pane;
#[cfg(not(target_arch = "wasm32"))]
pub mod export_full_dialog;
mod advanced_search;
pub mod first_run;
pub mod overlays;
pub mod question;
mod tag_column_dialog;
mod tag_pills;
pub mod sidebar;
pub mod top_bar;

pub use duplicates_merge_pane::DuplicatesMergePane;
pub use first_run::FirstRunStep;
pub use overlays::edge_cite_sidebar::{
    EDGE_CITE_HANDLE_H, EDGE_CITE_HANDLE_W, EDGE_CITE_SIDEBAR_W, EdgeCiteHandleView,
    EdgeCiteSidebarView,
};
pub use overlays::integration_dialog::{
    integration_dialog_desired_size, integration_dialog_window_spec,
    integration_dialog_window_title, IntegrationDialogView,
};
pub use overlays::OverlayHostView;
pub use sidebar::SidebarView;
pub use top_bar::{DragTabGhost, DragTabPayload, TopBarView, top_bar_height};

/// A size in pixels for a box that holds text: unchanged up to a `theme.scale` of 1.2 (a text
/// size of about 16), then growing with the text, as the item table's rows do.
pub(crate) fn grow(scale: f32, size: f32) -> f32 {
    size * (scale / 1.2).max(1.0)
}

/// Internal bridge allowing a tag context menu's "Remove colour" action to target
/// the right-clicked tag without modifying `zn-ui-state`'s `MenuAction` enum.
pub(crate) struct RemoveTagColorTarget(pub Option<String>);

impl gpui::Global for RemoveTagColorTarget {}
