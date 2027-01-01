//! What Zinc fetches from the web: the HTTP client, institution proxies, open-access full text
//! and site icons.

pub mod favicon_cache;
pub mod fulltext_finder;
pub mod fulltext_sources;
pub mod http_client;
#[cfg(not(target_arch = "wasm32"))]
pub mod item_pdf;
pub mod proxies;

pub use fulltext_finder::{
    FullTextJobProgress, FullTextMatch, extract_pdf_from_html, find_open_access_pdf,
    find_open_access_pdf_with, run_fulltext_batch_with,
};
pub use http_client::UreqHttpBackend;
#[cfg(not(target_arch = "wasm32"))]
pub mod live_updates;
