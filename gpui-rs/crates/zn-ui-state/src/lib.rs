pub mod attachment_kind;
pub mod backend;
pub mod collection_style;
pub mod demo;
pub mod types;

pub use attachment_kind::{AttachmentKind, classify_attachment, image_mime_for};
pub use backend::{
    AppState, ExternalOpenHook, CitationCopy, CitePreviewRequest, CitePreviewResult, compute_cite_preview,
    evaluate_saved_search, item_matches_condition, item_matches_saved_search,
};
#[cfg(not(target_arch = "wasm32"))]
pub use backend::default_user_db_path;
pub use collection_style::*;
pub use types::*;

pub use zn_db::db::{
    collections::Collection,
    items::{ChildSummary, ItemDetail, ItemGroup, ItemSummary, ItemTag, RelatedItem},
    libraries::Library,
    tags::{TagColor, TagCount},
};
pub use zn_search::search::fts::SearchHit;
