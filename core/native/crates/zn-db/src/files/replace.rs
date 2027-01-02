//! Atomic PDF attachment replacement and annotation shift (`core/src/files/replace.ts`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use zn_base::error::{CoreError, CoreResult};
use crate::files::pageops::{ShiftResult, shift_annotations, validate_deleted_pages};
#[cfg(not(target_arch = "wasm32"))]
use crate::files::storage::now_iso_utc;
use crate::files::storage::{
    FilesConfig, assert_item_files_writable, path_basename, path_dirname,
    resolve_stored_path,
};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaceResult {
    pub ok: bool,
    pub size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentRecord {
    pub item_key: String,
    pub link_mode: String,
    pub content_type: Option<String>,
    pub path: Option<String>,
    pub url: Option<String>,
}

pub fn get_attachment(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    zotero_base: Option<&str>,
    key: &str,
) -> CoreResult<Option<AttachmentRecord>> {
    let rows = db.query_rows(
        "SELECT item_key, link_mode, content_type, path, url FROM attachments WHERE item_key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(r) = rows.first() else {
        return Ok(None);
    };
    let resolved = resolve_stored_path(cfg, zotero_base, r.get_str("path"));
    Ok(Some(AttachmentRecord {
        item_key: r.get_str("item_key").unwrap_or("").to_owned(),
        link_mode: r.get_str("link_mode").unwrap_or("").to_owned(),
        content_type: r.get_str("content_type").map(str::to_owned),
        path: resolved,
        url: r.get_str("url").map(str::to_owned),
    }))
}

/// Standard base64 decoder (ignores ASCII whitespace, validates padding and alphabet).
pub fn decode_base64(input: &str) -> CoreResult<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if !clean.len().is_multiple_of(4) {
        return Err(CoreError::http(400, "invalid base64 payload"));
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    let chunks = clean.chunks_exact(4);
    let total = chunks.len();
    for (idx, c) in chunks.enumerate() {
        let a = val(c[0]).ok_or_else(|| CoreError::http(400, "invalid base64 payload"))?;
        let b = val(c[1]).ok_or_else(|| CoreError::http(400, "invalid base64 payload"))?;
        let pad2 = c[2] == b'=';
        let pad3 = c[3] == b'=';
        if (pad2 && !pad3) || ((pad2 || pad3) && idx + 1 != total) {
            return Err(CoreError::http(400, "invalid base64 payload"));
        }
        let v2 = if pad2 {
            0
        } else {
            val(c[2]).ok_or_else(|| CoreError::http(400, "invalid base64 payload"))?
        };
        let v3 = if pad3 {
            0
        } else {
            val(c[3]).ok_or_else(|| CoreError::http(400, "invalid base64 payload"))?
        };
        out.push((a << 2) | (b >> 4));
        if !pad2 {
            out.push((b << 4) | (v2 >> 2));
        }
        if !pad3 {
            out.push((v2 << 6) | v3);
        }
    }
    Ok(out)
}

pub fn parse_replace_json_body(json_text: &str) -> CoreResult<(Vec<u8>, Vec<u32>)> {
    let parsed: Value = serde_json::from_str(json_text)
        .map_err(|_| CoreError::http(400, "the body must be JSON {dataBase64}"))?;
    let Some(obj) = parsed.as_object() else {
        return Err(CoreError::http(400, "the body must be JSON {dataBase64}"));
    };
    let deleted_pages = validate_deleted_pages(obj.get("deletedPages"))?;
    let Some(b64) = obj.get("dataBase64").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Err(CoreError::http(400, "dataBase64 (the new file) is required"));
    };
    let body = decode_base64(b64)?;
    Ok((body, deleted_pages))
}

/// Whether a PDF with the given leading bytes (`head`), trailing bytes (`tail`) and `total_len`
/// starts as a PDF and ends with a valid `startxref` pointer.
pub fn is_whole_pdf_parts(head: &[u8], tail: &[u8], total_len: u64) -> bool {
    const START: &[u8] = b"startxref";
    let Some(at) = tail.windows(START.len()).rposition(|w| w == START) else {
        return false;
    };
    let offset = tail[at + START.len()..].trim_ascii_start();
    let digits = offset.iter().take_while(|b| b.is_ascii_digit()).count();
    let offset = std::str::from_utf8(&offset[..digits])
        .ok()
        .and_then(|n| n.parse::<u64>().ok());
    head.windows(5).any(|w| w == b"%PDF-") && offset.is_some_and(|n| n < total_len)
}

/// Whether `bytes` start as a PDF and end with the pointer to its table of contents, without which
/// a reader has to guess. A file that was cut off, or that only looks like a PDF, does not.
pub fn is_whole_pdf(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    let tail = &bytes[bytes.len().saturating_sub(2048)..];
    is_whole_pdf_parts(head, tail, bytes.len() as u64)
}

/// Like [`is_whole_pdf`], reading only the start and end of an open file handle.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_whole_pdf_reader(file: &mut std::fs::File) -> std::io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};

    let total_len = file.metadata()?.len();
    file.seek(SeekFrom::Start(0))?;
    let head_len = usize::try_from(total_len.min(1024)).unwrap_or(1024);
    let mut head = vec![0u8; head_len];
    file.read_exact(&mut head)?;
    let tail_len = usize::try_from(total_len.min(2048)).unwrap_or(2048);
    let tail_start = total_len.saturating_sub(tail_len as u64);
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;
    Ok(is_whole_pdf_parts(&head, &tail, total_len))
}

/// Like [`is_whole_pdf`], reading only the start and end of the file on disk.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_whole_pdf_file(path: &str) -> std::io::Result<bool> {
    let mut file = std::fs::File::open(path)?;
    is_whole_pdf_reader(&mut file)
}

pub fn validate_pdf_bytes(body: &[u8]) -> CoreResult<()> {
    if !is_whole_pdf(body) {
        return Err(CoreError::http(400, "the body is not a complete PDF"));
    }
    Ok(())
}

fn load_annotations(db: &dyn SqlBackend, attachment_key: &str) -> CoreResult<Vec<Value>> {
    let rows = db.query_rows(
        "SELECT data FROM annotations WHERE attachment_key = ?",
        &[SqlValue::Text(attachment_key.to_owned())],
    )?;
    let mut anns = Vec::with_capacity(rows.len());
    for r in rows {
        if let Some(s) = r.get_str("data")
            && let Ok(v) = serde_json::from_str::<Value>(s)
        {
            anns.push(v);
        }
    }
    anns.sort_by(|a, b| {
        let sa = a.get("sortIndex").and_then(Value::as_str).unwrap_or("");
        let sb = b.get("sortIndex").and_then(Value::as_str).unwrap_or("");
        sa.cmp(sb)
    });
    Ok(anns)
}

fn apply_annotation_shift(
    db: &dyn SqlBackend,
    attachment_key: &str,
    shift: &ShiftResult,
    now_iso: &str,
) -> CoreResult<()> {
    for ann in &shift.changed {
        let Some(id) = ann.get("id").and_then(Value::as_str) else {
            return Err(CoreError::http(400, "annotation id is required"));
        };
        let dm = ann
            .get("dateModified")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(now_iso);
        let changes = db.execute(
            "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES(?, ?, ?, ?)
             ON CONFLICT(key) DO UPDATE SET data = excluded.data, date_modified = excluded.date_modified
             WHERE annotations.attachment_key = excluded.attachment_key",
            &[
                SqlValue::Text(id.to_owned()),
                SqlValue::Text(attachment_key.to_owned()),
                SqlValue::Text(ann.to_string()),
                SqlValue::Text(dm.to_owned()),
            ],
        )?;
        if changes == 0 {
            return Err(CoreError::http(
                409,
                "annotation id is already used by another attachment",
            ));
        }
    }
    for id in &shift.removed {
        db.execute(
            "DELETE FROM annotations WHERE key = ? AND attachment_key = ?",
            &[
                SqlValue::Text(id.clone()),
                SqlValue::Text(attachment_key.to_owned()),
            ],
        )?;
    }
    Ok(())
}

/// Portable implementation of `replaceAttachmentFile` over `FsBackend` + rename callback.
#[allow(clippy::too_many_arguments)]
pub fn replace_attachment_file_with(
    db: &dyn SqlBackend,
    cfg: &FilesConfig,
    zotero_base: Option<&str>,
    key: &str,
    body: &[u8],
    deleted_pages: &[u32],
    now_iso: &str,
    stamp: &str,
    fs: &dyn FsBackend,
    is_file: &dyn Fn(&str) -> bool,
    rename: &dyn Fn(&str, &str) -> CoreResult<()>,
) -> CoreResult<ReplaceResult> {
    let Some(att) = get_attachment(db, cfg, zotero_base, key)? else {
        return Err(CoreError::http(404, "attachment not found"));
    };
    assert_item_files_writable(db, key)?;
    let Some(att_path) = att.path else {
        return Err(CoreError::http(404, "file not found on disk"));
    };
    let ct = att
        .content_type
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    if !ct.is_empty() && ct != "application/pdf" {
        return Err(CoreError::http(
            415,
            format!("only PDF attachments can be replaced (this one is {ct})"),
        ));
    }
    if !fs.exists(&att_path) || !is_file(&att_path) {
        return Err(CoreError::http(404, "file not found on disk"));
    }
    validate_pdf_bytes(body)?;

    let dir = path_dirname(&att_path);
    let base = path_basename(&att_path);
    let tmp = if dir.is_empty() {
        format!(".{base}.{stamp}.zn-tmp")
    } else {
        zn_base::util::platform_dirs::join_path(&dir, &[&format!(".{base}.{stamp}.zn-tmp")])
    };
    let shift = if deleted_pages.is_empty() {
        ShiftResult::default()
    } else {
        let anns = load_annotations(db, key)?;
        shift_annotations(&anns, deleted_pages, now_iso)
    };
    let with_annotations = !shift.changed.is_empty() || !shift.removed.is_empty();

    let mut backup: Option<String> = None;
    let mut swapped = false;

    let step = (|| -> CoreResult<()> {
        fs.write_bytes(&tmp, body)?;
        if !with_annotations {
            rename(&tmp, &att_path)?;
        } else {
            let bak = if dir.is_empty() {
                format!(".{base}.{stamp}.zn-bak")
            } else {
                zn_base::util::platform_dirs::join_path(&dir, &[&format!(".{base}.{stamp}.zn-bak")])
            };
            let orig_bytes = fs.read_bytes(&att_path)?;
            fs.write_bytes(&bak, &orig_bytes)?;
            backup = Some(bak);

            db.begin_transaction()?;
            let tx_res = (|| -> CoreResult<()> {
                apply_annotation_shift(db, key, &shift, now_iso)?;
                rename(&tmp, &att_path)?;
                swapped = true;
                Ok(())
            })();
            if let Err(e) = tx_res {
                let _ = db.rollback();
                return Err(e);
            }
            if let Err(e) = db.commit() {
                return Err(e);
            }
            swapped = false;
            if let Some(ref bak) = backup {
                let _ = fs.remove_file(bak);
            }
            backup = None;
        }
        Ok(())
    })();

    if let Err(e) = step {
        if swapped && let Some(ref bak) = backup {
            if rename(bak, &att_path).is_ok() {
                backup = None;
            }
        }
        if let Some(ref bak) = backup
            && !swapped
        {
            let _ = fs.remove_file(bak);
        }
        let _ = fs.remove_file(&tmp);
        return Err(match e {
            CoreError::Http { .. } => e,
            other => CoreError::http(500, format!("the file could not be replaced: {other}")),
        });
    }

    Ok(ReplaceResult {
        ok: true,
        size: body.len(),
    })
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct ReplaceHooks<'a> {
    pub before_swap: Option<&'a dyn Fn() -> CoreResult<()>>,
    pub after_annotations_before_swap: Option<&'a dyn Fn() -> CoreResult<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
fn map_io_replace_error(err: &std::io::Error) -> CoreError {
    if err.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(5) | Some(32) | Some(16) | Some(13))
    {
        let code = if err.raw_os_error() == Some(32) || err.raw_os_error() == Some(16) {
            "EBUSY"
        } else if err.raw_os_error() == Some(5) {
            "EPERM"
        } else {
            "EACCES"
        };
        CoreError::http(
            409,
            format!(
                "the file could not be replaced: it is in use or read-only ({code}). Close it in other programs and try again."
            ),
        )
    } else {
        CoreError::http(500, format!("the file could not be replaced: {err}"))
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn replace_attachment_file_bytes(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    key: &str,
    body: &[u8],
    deleted_pages: &[u32],
    hooks: ReplaceHooks<'_>,
) -> CoreResult<ReplaceResult> {
    use std::io::Write;
    use std::path::Path;

    let cfg = crate::files::storage::read_config(db_file);
    let z_base = crate::files::storage::zotero_base_pref(profiles_dir);
    let Some(att) = get_attachment(db, &cfg, z_base.as_deref(), key)? else {
        return Err(CoreError::http(404, "attachment not found"));
    };
    assert_item_files_writable(db, key)?;
    let Some(att_path) = att.path else {
        return Err(CoreError::http(404, "file not found on disk"));
    };
    let ct = att
        .content_type
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    if !ct.is_empty() && ct != "application/pdf" {
        return Err(CoreError::http(
            415,
            format!("only PDF attachments can be replaced (this one is {ct})"),
        ));
    }
    if !Path::new(&att_path).is_file() {
        return Err(CoreError::http(404, "file not found on disk"));
    }
    validate_pdf_bytes(body)?;

    let now_iso = now_iso_utc();
    let shift = if deleted_pages.is_empty() {
        ShiftResult::default()
    } else {
        let anns = load_annotations(db, key)?;
        shift_annotations(&anns, deleted_pages, &now_iso)
    };
    let with_annotations = !shift.changed.is_empty() || !shift.removed.is_empty();

    let dir = Path::new(&att_path)
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let base = Path::new(&att_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file.pdf");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let stamp = format!("{}.{nanos}", std::process::id());
    let tmp = dir.join(format!(".{base}.{stamp}.zn-tmp"));

    let mut backup: Option<std::path::PathBuf> = None;
    let mut swapped = false;

    let step = (|| -> CoreResult<()> {
        {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(|e| map_io_replace_error(&e))?;
            f.write_all(body).map_err(|e| map_io_replace_error(&e))?;
            f.sync_all().map_err(|e| map_io_replace_error(&e))?;
        }
        if !with_annotations {
            if let Some(h) = hooks.before_swap {
                h()?;
            }
            std::fs::rename(&tmp, &att_path).map_err(|e| map_io_replace_error(&e))?;
        } else {
            let bak = dir.join(format!(".{base}.{stamp}.zn-bak"));
            std::fs::copy(&att_path, &bak).map_err(|e| map_io_replace_error(&e))?;
            backup = Some(bak);

            db.begin_transaction()?;
            let tx_res = (|| -> CoreResult<()> {
                apply_annotation_shift(db, key, &shift, &now_iso)?;
                if let Some(h) = hooks.after_annotations_before_swap {
                    h()?;
                }
                if let Some(h) = hooks.before_swap {
                    h()?;
                }
                std::fs::rename(&tmp, &att_path).map_err(|e| map_io_replace_error(&e))?;
                swapped = true;
                Ok(())
            })();
            if let Err(e) = tx_res {
                let _ = db.rollback();
                return Err(e);
            }
            db.commit()?;
            swapped = false;
            if let Some(ref bak) = backup {
                let _ = std::fs::remove_file(bak);
            }
            backup = None;
        }
        Ok(())
    })();

    if let Err(e) = step {
        if swapped && let Some(ref bak) = backup {
            if std::fs::rename(bak, &att_path).is_ok() {
                backup = None;
            }
        }
        if let Some(ref bak) = backup
            && !swapped
        {
            let _ = std::fs::remove_file(bak);
        }
        let _ = std::fs::remove_file(&tmp);
        return Err(match e {
            CoreError::Http { .. } => e,
            other => CoreError::http(500, format!("the file could not be replaced: {other}")),
        });
    }

    Ok(ReplaceResult {
        ok: true,
        size: body.len(),
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn replace_attachment_file(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    profiles_dir: Option<&str>,
    key: &str,
    json_body: &str,
) -> CoreResult<ReplaceResult> {
    let (bytes, deleted_pages) = parse_replace_json_body(json_body)?;
    replace_attachment_file_bytes(
        db,
        db_file,
        profiles_dir,
        key,
        &bytes,
        &deleted_pages,
        ReplaceHooks::default(),
    )
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::db::rusqlite_backend::RusqliteBackend;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let id = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("zn-replace-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn setup_pdf_with_annotations(dir: &std::path::Path) -> (RusqliteBackend, String, String, String) {
        let db_file = dir.join("library.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_file).unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified) VALUES('PAR00001', 'journalArticle', 'Paper', '{}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')",
            &[],
        ).unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified) VALUES('ATT00001', 'attachment', 'PAR00001', 'paper.pdf', '{}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')",
            &[],
        ).unwrap();
        let att_dir = dir.join("storage").join("ATT00001");
        std::fs::create_dir_all(&att_dir).unwrap();
        let pdf_path = att_dir.join("paper.pdf").to_string_lossy().into_owned();
        std::fs::write(&pdf_path, b"%PDF-1.4 original").unwrap();
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES('ATT00001', 'imported_file', 'application/pdf', ?)",
            &[SqlValue::Text(pdf_path.clone())],
        ).unwrap();
        for (id, page) in [("ANNOAAA1", 0), ("ANNOAAA2", 1), ("ANNOAAA3", 2)] {
            let ann = json!({
                "id": id,
                "type": "highlight",
                "sortIndex": format!("{page:05}|000100|00200"),
                "pageLabel": (page + 1).to_string(),
                "position": { "pageIndex": page, "rects": [] },
                "dateModified": "2024-01-01T00:00:00Z"
            });
            db.execute(
                "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES(?, 'ATT00001', ?, '2024-01-01T00:00:00Z')",
                &[SqlValue::Text(id.to_owned()), SqlValue::Text(ann.to_string())],
            ).unwrap();
        }
        (db, db_file, "ATT00001".to_owned(), pdf_path)
    }

    #[test]
    fn a_file_that_only_starts_like_a_pdf_is_refused() {
        let whole = b"%PDF-1.7\n1 0 obj<<>>endobj\nxref\n0 0\ntrailer<<>>\nstartxref\n28\n%%EOF\n";
        assert!(is_whole_pdf(whole));
        for bad in [&b"%PDF-abc"[..], b"", &whole[..whole.len() - 12], b"startxref\n0\n%%EOF", b"%PDF-1.7\nstartxref\n99999\n%%EOF"] {
            assert!(!is_whole_pdf(bad) && validate_pdf_bytes(bad).is_err(), "{bad:?}");
        }
        let tmp = TempDir::new();
        let good_path = tmp.0.join("good.pdf");
        std::fs::write(&good_path, whole).unwrap();
        assert!(is_whole_pdf_file(good_path.to_str().unwrap()).unwrap());
        let bad_path = tmp.0.join("bad.pdf");
        std::fs::write(&bad_path, &whole[..whole.len() - 12]).unwrap();
        assert!(!is_whole_pdf_file(bad_path.to_str().unwrap()).unwrap());
        let empty_path = tmp.0.join("empty.pdf");
        std::fs::write(&empty_path, b"").unwrap();
        assert!(!is_whole_pdf_file(empty_path.to_str().unwrap()).unwrap());
    }

    #[test]
    fn atomic_page_deletion_updates_file_and_annotations_together() {
        let tmp = TempDir::new();
        let (db, db_file, key, pdf_path) = setup_pdf_with_annotations(&tmp.0);
        let new_pdf = b"%PDF-1.4\nshorter\nstartxref\n0\n%%EOF\n";
        let res = replace_attachment_file_bytes(
            &db,
            Some(&db_file),
            None,
            &key,
            new_pdf,
            &[1],
            ReplaceHooks::default(),
        )
        .unwrap();
        assert!(res.ok);
        assert_eq!(res.size, new_pdf.len());
        assert_eq!(std::fs::read(&pdf_path).unwrap(), new_pdf);
        let rows = db
            .query_rows(
                "SELECT key, data FROM annotations WHERE attachment_key = ? ORDER BY key",
                &[SqlValue::Text(key.clone())],
            )
            .unwrap();
        let keys: Vec<&str> = rows.iter().map(|r| r.get_str("key").unwrap()).collect();
        assert_eq!(keys, vec!["ANNOAAA1", "ANNOAAA3"]);
        let d3: Value = serde_json::from_str(rows[1].get_str("data").unwrap()).unwrap();
        assert_eq!(d3["position"]["pageIndex"], 1);
        assert!(d3["sortIndex"].as_str().unwrap().starts_with("00001|"));
        let dir_names: Vec<String> = std::fs::read_dir(tmp.0.join("storage").join("ATT00001"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(dir_names, vec!["paper.pdf"]);
    }

    #[test]
    fn annotation_failure_leaves_original_file_and_annotations_untouched() {
        let tmp = TempDir::new();
        let (db, db_file, key, pdf_path) = setup_pdf_with_annotations(&tmp.0);
        db.execute_batch(
            "CREATE TRIGGER refuse_ann BEFORE UPDATE ON annotations BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .unwrap();
        let err = replace_attachment_file_bytes(
            &db,
            Some(&db_file),
            None,
            &key,
            b"%PDF-1.4\nshorter\nstartxref\n0\n%%EOF\n",
            &[1],
            ReplaceHooks::default(),
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Http { .. }));
        assert_eq!(std::fs::read(&pdf_path).unwrap(), b"%PDF-1.4 original");
        let cnt = db
            .query_rows(
                "SELECT count(*) AS n FROM annotations WHERE attachment_key = ?",
                &[SqlValue::Text(key)],
            )
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(cnt, 3);
    }

    #[test]
    fn leftover_backup_that_cannot_be_removed_still_succeeds() {
        let tmp = TempDir::new();
        let (db, db_file, key, pdf_path) = setup_pdf_with_annotations(&tmp.0);
        let att_dir = tmp.0.join("storage").join("ATT00001");
        let hook = || -> CoreResult<()> {
            for entry in std::fs::read_dir(&att_dir).unwrap().flatten() {
                let p = entry.path();
                if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".zn-bak")) {
                    std::fs::remove_file(&p).unwrap();
                    std::fs::create_dir(&p).unwrap();
                    std::fs::write(p.join("keep"), b"x").unwrap();
                }
            }
            Ok(())
        };
        let res = replace_attachment_file_bytes(
            &db,
            Some(&db_file),
            None,
            &key,
            b"%PDF-1.4\nshorter\nstartxref\n0\n%%EOF\n",
            &[1],
            ReplaceHooks {
                after_annotations_before_swap: Some(&hook),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(res.ok);
        assert!(std::fs::read_to_string(&pdf_path).unwrap().contains("shorter"));
    }

    #[test]
    fn read_only_group_and_bad_body_return_expected_http_errors() {
        let tmp = TempDir::new();
        let (db, db_file, key, pdf_path) = setup_pdf_with_annotations(&tmp.0);
        db.execute(
            "INSERT INTO libraries(id, type, group_id, name, editable, files_editable) VALUES(2, 'group', 23, 'G', 1, 0)",
            &[],
        ).unwrap();
        db.execute("UPDATE items SET library_id = 2 WHERE key IN ('PAR00001', 'ATT00001')", &[]).unwrap();

        let err403 = replace_attachment_file(
            &db,
            Some(&db_file),
            None,
            &key,
            r#"{"dataBase64":"JVBERi0xLjQKb3RoZXI="}"#,
        )
        .unwrap_err();
        assert!(matches!(err403, CoreError::Http { status: 403, .. }));
        assert_eq!(std::fs::read(&pdf_path).unwrap(), b"%PDF-1.4 original");

        let err400 = parse_replace_json_body(r#"{"dataBase64":"JVBERi0xLjQK","deletedPages":[-1]}"#).unwrap_err();
        assert!(matches!(err400, CoreError::Http { status: 400, .. }));
    }
}
