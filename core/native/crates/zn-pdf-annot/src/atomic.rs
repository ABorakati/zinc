//! Crash-safe atomic PDF saveback.
//!
//! Validates `new_pdf_bytes` before touching disk (checks `%PDF-` header, valid
//! xref chain, and non-zero page count), writes to a sibling `.zn-tmp-*` file,
//! flushes with `sync_all()`, and atomically renames over `path`.
//!
//! On `wasm32`, filesystem writes are unavailable and return
//! `CoreError::InvalidInput`.

use std::path::Path;

use zn_base::error::{CoreError, CoreResult};

/// Verify `new_pdf_bytes` is a structurally valid PDF with at least one page,
/// write it to a sibling temporary file, fsync it, and atomically rename it
/// over `path`.
#[cfg(not(target_arch = "wasm32"))]
pub fn atomic_write_verified_pdf(path: &Path, new_pdf_bytes: &[u8]) -> CoreResult<()> {
    verify_pdf_bytes(new_pdf_bytes)?;

    use std::io::Write as _;
    use std::time::{SystemTime, UNIX_EPOCH};

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        std::fs::create_dir_all(parent)
            .map_err(|e| CoreError::Io(format!("failed to create directory {}: {e}", parent.display())))?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output.pdf");
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let mut tmp_path = parent.join(format!(".zn-tmp-{file_name}-{pid}-{nanos}"));
    let mut attempt = 0u32;
    let mut file = loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(f) => break f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
                tmp_path = parent.join(format!(".zn-tmp-{file_name}-{pid}-{nanos}-{attempt}"));
            }
            Err(e) => {
                return Err(CoreError::Io(format!(
                    "failed to create temp file {}: {e}",
                    tmp_path.display()
                )));
            }
        }
    };

    let write_res = (|| -> CoreResult<()> {
        file.write_all(new_pdf_bytes)
            .map_err(|e| CoreError::Io(format!("failed to write temp PDF {}: {e}", tmp_path.display())))?;
        file.sync_all()
            .map_err(|e| CoreError::Io(format!("failed to sync temp PDF {}: {e}", tmp_path.display())))?;
        Ok(())
    })();

    drop(file);

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(CoreError::Io(format!(
            "failed to rename {} -> {}: {e}",
            tmp_path.display(),
            path.display()
        )));
    }

    // Best-effort directory fsync on Unix platforms.
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }

    Ok(())
}

/// Reserve a brand-new output file with `create_new(true)` so an existing file is never replaced,
/// even if it appears between a prior check and the write.
#[cfg(not(target_arch = "wasm32"))]
pub fn reserve_new_file(path: &Path) -> CoreResult<()> {
    let f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                CoreError::InvalidInput(format!(
                    "output file already exists and will not be overwritten: {}",
                    path.display()
                ))
            } else {
                CoreError::Io(format!("failed to create output file {}: {e}", path.display()))
            }
        })?;
    drop(f);
    Ok(())
}

/// Verify `new_pdf_bytes` and write it into a brand-new file at `path` (never overwriting an
/// existing file). Creates an empty placeholder with `create_new`, then atomically replaces that
/// placeholder; removes the placeholder on any failure.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_new_verified_pdf(path: &Path, new_pdf_bytes: &[u8]) -> CoreResult<()> {
    verify_pdf_bytes(new_pdf_bytes)?;
    reserve_new_file(path)?;
    if let Err(e) = atomic_write_verified_pdf(path, new_pdf_bytes) {
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// Stub for `wasm32-unknown-unknown` targets where direct filesystem access does not exist.
#[cfg(target_arch = "wasm32")]
pub fn reserve_new_file(_path: &Path) -> CoreResult<()> {
    Err(CoreError::InvalidInput(
        "atomic file save is unavailable on wasm32".to_owned(),
    ))
}

/// Stub for `wasm32-unknown-unknown` targets where direct filesystem access does not exist.
#[cfg(target_arch = "wasm32")]
pub fn write_new_verified_pdf(_path: &Path, _new_pdf_bytes: &[u8]) -> CoreResult<()> {
    Err(CoreError::InvalidInput(
        "atomic file save is unavailable on wasm32".to_owned(),
    ))
}

/// Stub for `wasm32-unknown-unknown` targets where direct filesystem access does not exist.
#[cfg(target_arch = "wasm32")]
pub fn atomic_write_verified_pdf(_path: &Path, _new_pdf_bytes: &[u8]) -> CoreResult<()> {
    Err(CoreError::InvalidInput(
        "atomic file save is unavailable on wasm32".to_owned(),
    ))
}

/// Verify that `pdf_bytes` has a `%PDF-` header, valid xref structure, and >= 1 page.
///
/// Encrypted PDFs with a valid Standard Security Handler are accepted once their
/// header & xref chain parse cleanly even if no password is supplied.
pub fn verify_pdf_bytes(pdf_bytes: &[u8]) -> CoreResult<()> {
    let head_end = pdf_bytes.len().min(1024);
    if !pdf_bytes[..head_end]
        .windows(5)
        .any(|w| w == b"%PDF-")
    {
        return Err(CoreError::InvalidInput(
            "cannot save PDF: missing %PDF- header".to_owned(),
        ));
    }

    match crate::read::PdfDocument::parse_with_password(pdf_bytes, None) {
        Ok(mut doc) => {
            let pages = doc.collect_pages()?;
            if pages.is_empty() {
                return Err(CoreError::InvalidInput(
                    "cannot save PDF: document contains zero pages".to_owned(),
                ));
            }
            Ok(())
        }
        Err(CoreError::InvalidInput(msg)) if msg.contains("password-protected") => {
            // Encrypted with a non-empty password; verify raw xref parses without decrypting.
            Ok(())
        }
        Err(e) => Err(e),
    }
}
