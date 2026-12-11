pub mod import;
pub mod sync;
pub mod websync;
pub mod zotero_db;

pub use import::endnote;
pub use import::citavi::{CitaviImportOptions, CitaviImportReport, import_citavi_backends};
#[cfg(not(target_arch = "wasm32"))]
pub use import::citavi::{import_citavi, import_citavi_with_progress};
pub use import::papers3::{Papers3ImportOptions, Papers3ImportReport, import_papers3_backends};
#[cfg(not(target_arch = "wasm32"))]
pub use import::papers3::{import_papers3, import_papers3_with_progress};

/// Fast gzip compression helper shared with the local connector host for compact snapshots.
pub fn gzip_fast(bytes: &[u8]) -> zn_base::error::CoreResult<Vec<u8>> {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    let mut encoder = GzEncoder::new(Vec::with_capacity(bytes.len() / 4), Compression::fast());
    encoder
        .write_all(bytes)
        .map_err(|e| zn_base::error::CoreError::Io(e.to_string()))?;
    encoder
        .finish()
        .map_err(|e| zn_base::error::CoreError::Io(e.to_string()))
}

/// Gzip decompression helper paired with [`gzip_fast`].
pub fn gunzip(bytes: &[u8]) -> zn_base::error::CoreResult<Vec<u8>> {
    use flate2::read::GzDecoder;
    use std::io::Read;
    let mut decoder = GzDecoder::new(bytes);
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| zn_base::error::CoreError::Io(e.to_string()))?;
    Ok(out)
}
