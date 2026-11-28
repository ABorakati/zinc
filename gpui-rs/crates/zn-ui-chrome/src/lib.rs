pub mod overlays;
pub mod sidebar;
pub mod top_bar;

pub use overlays::OverlayHostView;
pub use sidebar::SidebarView;
pub use top_bar::TopBarView;

/// Internal bridge allowing a tag context menu's "Remove colour" action to target
/// the right-clicked tag without modifying `zn-ui-state`'s `MenuAction` enum.
pub(crate) struct RemoveTagColorTarget(pub Option<String>);

impl gpui::Global for RemoveTagColorTarget {}
