mod annotation_model;
pub mod annotation_popup;
mod annotation_store;
pub mod citations_overlay;
pub mod controls;
mod find_text;
pub mod gpu_render;
pub mod hayro_render;
pub mod ink_and_area;
pub mod pdf_engine;
pub mod pdf_virtualize_tiles;
pub mod plugin_pages;
#[cfg(test)]
mod reader_controls;
mod reader_view;
pub mod reading_selection;
pub mod reading_slice;
pub mod reading_view;
pub mod references_engine;
pub mod right_panel;
mod scrollbar;
pub mod session_and_ops;
mod sidebar;
pub mod tile_cache;
mod word_selection;

pub use annotation_popup::AnnotationPopupAction;
pub use citations_overlay::{
    place_floating_card, ActiveReaderPopover, BibEntryHit, DocumentIntelligence, FigureMentionHit,
    FloatingCardPlacement, InlineCitationHit, PdfLinkHit, SupplementaryMentionHit,
};
pub use ink_and_area::{
    append_ink_point, erase_ink_near, export_area_crop_png, save_annotations_to_pdf, AreaDraft,
    InkDraft,
};
pub use pdf_engine::{
    lookup_memory_pdf, register_memory_pdf, unregister_memory_pdf, NativePdfLink, NormalizedRect,
    OutlineEntry, PageAppearance, PageSection, PdfDocumentData, PdfLinkTarget, PdfLoadError,
    ReaderAnnotation, SearchMatch, TextWord,
};
pub use reader_view::{
    LinkCardProbe, ReadAloudProbe, ReaderView, ReadingViewProbe, ToolbarLayout,
};
pub use reading_view::{ReadingFigureAsset, ReadingViewAction, ReadingViewOptions, ReflowBlock};
pub use references_engine::{
    CitedByEntry, ExtractedFigure, ExtractedReference, ReaderDocumentAnalysis,
};
pub use right_panel::{RightPanelAction, RightPanelTab};
pub use session_and_ops::{AnnotationFilter, PageOpsSummary, ReaderSession};
pub use sidebar::SidebarTab;
