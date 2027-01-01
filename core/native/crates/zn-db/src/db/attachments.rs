//! Attachment lookup, primary-attachment selection, stored-path resolution, and bounded file-existence cache (`core/src/db.ts`).

use serde::{Deserialize, Serialize};

use crate::files::storage::path_basename;
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{FsBackend, SqlBackend, SqlRow, SqlValue};

pub const RELATIVE_PREFIX: &str = "attachments:";

/// The name of an attachment's file, for queries with `items i` and `attachments a`. See [`row_file_name`].
pub const FILE_NAME_COLUMN: &str = "coalesce(json_extract(i.data, '$.filename'), a.path) AS file_name";

/// The file name in a row with [`FILE_NAME_COLUMN`].
pub fn row_file_name(row: &SqlRow) -> &str {
    path_basename(row.get_str("file_name").unwrap_or_default())
}

/// Whether a file name is that of a file in which assistants keep their notes: `AGENTS.md` or `AGENTS-<name>.md`.
pub fn is_agent_file(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "agents.md" || (name.starts_with("agents-") && name.ends_with(".md"))
}

pub fn agent_file_name(name: Option<&str>) -> String {
    name.map_or("AGENTS.md".to_owned(), |name| format!("AGENTS-{name}.md"))
}

/// Whether `place`, a collection or a paper, is in a group library and has no agent file with the name `file`.
pub fn is_new_agent_file_in_group(db: &dyn SqlBackend, place: &str, file: &str) -> CoreResult<bool> {
    let place = [SqlValue::Text(place.to_owned())];
    let group = db.query_rows(
        "SELECT 1 FROM libraries WHERE type = 'group' AND id IN (
             SELECT library_id FROM items WHERE key = ?1 UNION ALL SELECT library_id FROM collections WHERE key = ?1)",
        &place,
    )?;
    if group.is_empty() {
        return Ok(false);
    }
    let files = db.query_rows(
        &format!(
            "SELECT {FILE_NAME_COLUMN} FROM items i JOIN attachments a ON a.item_key = i.key
             WHERE i.deleted = 0 AND (i.parent_key = ?1 OR (i.parent_key IS NULL
                 AND i.key IN (SELECT item_key FROM collection_items WHERE collection_key = ?1)))"
        ),
        &place,
    )?;
    Ok(!files.iter().any(|row| row_file_name(row).eq_ignore_ascii_case(file)))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRow {
    pub item_key: String,
    pub link_mode: String,
    pub content_type: Option<String>,
    pub path: Option<String>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrimaryAttachment {
    pub key: String,
    pub content_type: String,
    /// Raw `attachments.path` from SQLite for zero-SQLite in-process resolution.
    /// Skipped in JSON serialization so HTTP/MCP responses stay unchanged and never leak host paths.
    #[serde(skip)]
    pub path: Option<String>,
}

/// Which files open in the reader, the best first. Parameters such as `; charset=...` do not count.
pub fn content_rank(ct: Option<&str>) -> u8 {
    let base = ct.unwrap_or("").split(';').next().unwrap_or("").trim();
    let is = |t: &str| base.eq_ignore_ascii_case(t);
    if is("application/pdf") {
        0
    } else if is("application/epub+zip") {
        1
    } else if is("text/html") || is("application/xhtml+xml") {
        2
    } else {
        99
    }
}

/// The main file of a paper, which opens with it: a PDF first, and of two files of one type the one
/// that is on this computer.
pub fn main_file(db: &dyn SqlBackend, item_key: &str) -> CoreResult<Option<String>> {
    let rows = db.query_rows(
        "SELECT i.key, a.content_type, a.path FROM items i JOIN attachments a ON a.item_key = i.key
         WHERE i.parent_key = ? AND i.deleted = 0 AND i.item_type = 'attachment'
           AND a.link_mode IS NOT 'linked_url'
         ORDER BY i.date_added, i.key",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let ranked = rows.iter().filter_map(|r| {
        let rank = content_rank(r.get_str("content_type"));
        let missing = r.get_str("path").is_none_or(str::is_empty);
        (rank < 99).then_some(((rank, missing), r.get_str("key")?))
    });
    Ok(ranked.min_by_key(|(rank, _)| *rank).map(|(_, key)| key.to_owned()))
}

pub fn pick_primary(children: &[(&str, Option<&str>)]) -> Option<PrimaryAttachment> {
    let mut best: Option<PrimaryAttachment> = None;
    let mut best_rank = 99u8;
    for &(key, ct) in children {
        let r = content_rank(ct);
        if r < best_rank {
            best_rank = r;
            best = Some(PrimaryAttachment {
                key: key.to_owned(),
                content_type: ct.unwrap_or("").to_owned(),
                path: None,
            });
        }
    }
    best
}

/// Resolve a stored `attachments.path` (`attachments:<rel>` or literal path) against `base` without escaping `base`.
pub fn resolve_stored_path_with_base(raw: Option<&str>, base: Option<&str>) -> Option<String> {
    let raw = raw.filter(|s| !s.is_empty())?;
    let Some(rel_raw) = raw.strip_prefix(RELATIVE_PREFIX) else {
        return Some(raw.to_owned());
    };
    let base = base.filter(|s| !s.is_empty())?;
    let mut parts: Vec<&str> = Vec::new();
    let norm_rel = rel_raw.replace('\\', "/");
    for seg in norm_rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return None;
    }
    let sep = if base.contains('\\') && !base.contains('/') {
        '\\'
    } else {
        '/'
    };
    let base_trimmed = base.trim_end_matches(['/', '\\']);
    if base_trimmed.is_empty() {
        return Some(format!("{sep}{}", parts.join(&sep.to_string())));
    }
    Some(format!("{base_trimmed}{sep}{}", parts.join(&sep.to_string())))
}

pub fn get_attachment_with_base(
    db: &dyn SqlBackend,
    key: &str,
    base_dir: Option<&str>,
) -> CoreResult<Option<AttachmentRow>> {
    let rows = db.query_rows(
        "SELECT item_key, link_mode, content_type, path, url FROM attachments WHERE item_key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(r) = rows.first() else {
        return Ok(None);
    };
    let raw_path = r.get_str("path");
    Ok(Some(AttachmentRow {
        item_key: r.get_str("item_key").unwrap_or(key).to_owned(),
        link_mode: r.get_str("link_mode").unwrap_or("linked_url").to_owned(),
        content_type: r.get_str("content_type").map(str::to_owned),
        path: resolve_stored_path_with_base(raw_path, base_dir),
        url: r.get_str("url").map(str::to_owned),
    }))
}

pub fn get_attachment(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<AttachmentRow>> {
    get_attachment_with_base(db, key, None)
}

pub fn require_attachment(db: &dyn SqlBackend, key: &str) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT 1 FROM items WHERE key = ? AND item_type = 'attachment'",
        &[SqlValue::Text(key.to_owned())],
    )?;
    if rows.is_empty() {
        return Err(CoreError::http(404, "attachment not found"));
    }
    Ok(())
}

pub fn insert_attachment_row(
    db: &dyn SqlBackend,
    key: &str,
    link_mode: &str,
    content_type: Option<&str>,
    path: Option<&str>,
    url: Option<&str>,
) -> CoreResult<()> {
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, ?, ?)",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(link_mode.to_owned()),
            content_type.map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null),
            path.map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null),
            url.map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null),
        ],
    )?;
    Ok(())
}

pub fn update_attachment_fields(
    db: &dyn SqlBackend,
    key: &str,
    link_mode: Option<&str>,
    content_type: Option<Option<&str>>,
    url: Option<Option<&str>>,
) -> CoreResult<()> {
    if let Some(u) = url {
        let v = u.filter(|s| !s.is_empty()).map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null);
        db.execute(
            "UPDATE attachments SET url = ? WHERE item_key = ?",
            &[v, SqlValue::Text(key.to_owned())],
        )?;
    }
    if let Some(ct) = content_type {
        let v = ct.filter(|s| !s.is_empty()).map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null);
        db.execute(
            "UPDATE attachments SET content_type = ? WHERE item_key = ?",
            &[v, SqlValue::Text(key.to_owned())],
        )?;
    }
    if let Some(lm) = link_mode.filter(|s| !s.is_empty()) {
        db.execute(
            "UPDATE attachments SET link_mode = ? WHERE item_key = ?",
            &[SqlValue::Text(lm.to_owned()), SqlValue::Text(key.to_owned())],
        )?;
    }
    Ok(())
}

/// Portable file existence helper over `FsBackend`.
pub fn file_exists_with(path: Option<&str>, fs: &dyn FsBackend) -> bool {
    path.is_some_and(|p| !p.is_empty() && fs.exists(p))
}

#[cfg(not(target_arch = "wasm32"))]
mod native_cache {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    const FILE_CACHE_TTL: Duration = Duration::from_millis(5000);
    const FILE_CACHE_MAX: usize = 5000;

    struct Entry {
        ok: bool,
        at: Instant,
    }

    static FILE_CACHE: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();

    fn cache() -> &'static Mutex<HashMap<String, Entry>> {
        FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// Cached filesystem existence check (5 s TTL, bounded to 5000 entries), matching `fileExists` in `core/src/db.ts`.
    pub fn file_exists(path: Option<&str>) -> bool {
        let Some(p) = path.filter(|s| !s.is_empty()) else {
            return false;
        };
        let now = Instant::now();
        {
            let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(p) {
                if now.duration_since(hit.at) < FILE_CACHE_TTL {
                    return hit.ok;
                }
            }
        }
        let ok = Path::new(p).exists();
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(p.to_owned(), Entry { ok, at: now });
        if guard.len() > FILE_CACHE_MAX {
            guard.retain(|_, e| now.duration_since(e.at) < FILE_CACHE_TTL);
            if guard.len() > FILE_CACHE_MAX {
                guard.clear();
            }
        }
        ok
    }

    pub fn file_cache_size() -> usize {
        cache().lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn clear_file_cache() {
        cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native_cache::{clear_file_cache, file_cache_size, file_exists};

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::db::rusqlite_backend::RusqliteBackend;

    #[test]
    fn pick_primary_prefers_pdf_then_epub_then_html() {
        assert_eq!(
            pick_primary(&[
                ("A1", Some("text/html")),
                ("A2", Some("application/epub+zip")),
                ("A3", Some("application/pdf")),
            ]),
            Some(PrimaryAttachment {
                key: "A3".into(),
                content_type: "application/pdf".into(),
                path: None,
            })
        );
        assert_eq!(
            pick_primary(&[("A1", Some("text/plain"))]),
            None
        );
    }

    #[test]
    fn an_agent_file_is_new_until_the_place_in_the_group_has_it() {
        assert_eq!(agent_file_name(None), "AGENTS.md");
        assert_eq!(agent_file_name(Some("methods")), "AGENTS-methods.md");

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute_batch(
            "INSERT INTO libraries(id, type, group_id, name) VALUES(2, 'group', 7, 'Ours');
             INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
             VALUES('PAPERAA1', 'journalArticle', NULL, 'Mine', '{}', '2026-01-01', '2026-01-01', 1),
                   ('PAPERAA2', 'journalArticle', NULL, 'Ours', '{}', '2026-01-01', '2026-01-01', 2),
                   ('NOTESAA2', 'attachment', 'PAPERAA2', 'AI notes', '{}', '2026-01-01', '2026-01-01', 2);
             INSERT INTO attachments(item_key, link_mode, path) VALUES('NOTESAA2', 'imported_file', 'AGENTS.md');",
        )
        .unwrap();
        let is_new = |place: &str, file: &str| is_new_agent_file_in_group(&db, place, file).unwrap();
        assert!(!is_new("PAPERAA2", "AGENTS.md"), "it is there");
        assert!(is_new("PAPERAA2", "AGENTS-methods.md"));
        assert!(!is_new("PAPERAA1", "AGENTS.md"), "not in a group");
    }

    #[test]
    fn resolve_stored_path_prevents_traversal() {
        assert_eq!(
            resolve_stored_path_with_base(Some("attachments:sub/file.pdf"), Some("/base/dir")),
            Some("/base/dir/sub/file.pdf".into())
        );
        assert_eq!(
            resolve_stored_path_with_base(Some("attachments:../secret.pdf"), Some("/base/dir")),
            None
        );
        assert_eq!(
            resolve_stored_path_with_base(Some("/abs/path.pdf"), Some("/base/dir")),
            Some("/abs/path.pdf".into())
        );
        assert_eq!(
            resolve_stored_path_with_base(Some("attachments:file.pdf"), None),
            None
        );
    }

    #[test]
    fn exhaustive_path_traversal_isolation_proof() {
        const ALPHABET: [&str; 5] = ["", ".", "..", "a", "b"];
        const SEPARATORS: [&str; 2] = ["/", "\\"];
        const BASES: [(&str, char); 2] = [("/vault/base", '/'), (r"C:\vault\base", '\\')];

        for &(base, base_sep) in &BASES {
            let expected_prefix = format!("{base}{base_sep}");
            let mut total_checked = 0usize;
            let mut len5_checked = 0usize;
            let mut accepted = 0usize;
            let mut rejected = 0usize;

            for len in 1..=5usize {
                let total_seqs = ALPHABET.len().pow(len as u32);
                for sep in SEPARATORS {
                    for mut code in 0..total_seqs {
                        let mut segs = Vec::with_capacity(len);
                        for _ in 0..len {
                            segs.push(ALPHABET[code % ALPHABET.len()]);
                            code /= ALPHABET.len();
                        }

                        // Algebraic specification: accepted iff every prefix has
                        // normal_count >= dotdot_count AND final normal_count > dotdot_count.
                        let mut normal_count = 0usize;
                        let mut dotdot_count = 0usize;
                        let mut prefix_safe = true;
                        for &seg in &segs {
                            match seg {
                                "" | "." => {}
                                ".." => dotdot_count += 1,
                                _ => normal_count += 1,
                            }
                            if normal_count < dotdot_count {
                                prefix_safe = false;
                            }
                        }
                        let should_accept = prefix_safe && normal_count > dotdot_count;

                        let rel = segs.join(sep);
                        let raw = format!("{RELATIVE_PREFIX}{rel}");
                        let actual = resolve_stored_path_with_base(Some(&raw), Some(base));

                        assert_eq!(
                            actual.is_some(),
                            should_accept,
                            "algebraic mismatch for base={base:?} sep={sep:?} segs={segs:?} raw={raw:?} actual={actual:?}"
                        );

                        if let Some(resolved) = actual {
                            accepted += 1;
                            assert!(
                                resolved.starts_with(base) && resolved.starts_with(&expected_prefix),
                                "resolved path {resolved:?} does not strictly begin with base {base:?} (raw={raw:?})"
                            );
                            assert!(
                                resolved.len() > expected_prefix.len(),
                                "resolved path {resolved:?} must descend strictly below base {base:?}"
                            );
                            assert!(
                                resolved.split(['/', '\\']).all(|comp| comp != ".."),
                                "resolved path {resolved:?} leaked a '..' component (raw={raw:?})"
                            );
                        } else {
                            rejected += 1;
                        }

                        total_checked += 1;
                        if len == 5 {
                            len5_checked += 1;
                        }
                    }
                }
            }

            assert_eq!(len5_checked, 5usize.pow(5) * 2);
            assert_eq!(total_checked, (5 + 25 + 125 + 625 + 3125) * 2);
            assert!(accepted > 0 && rejected > 0);
        }
    }

    #[test]
    fn file_exists_cache_stays_bounded() {
        clear_file_cache();
        let tmp = std::env::temp_dir().join(format!("zn-att-cache-{}.tmp", std::process::id()));
        std::fs::write(&tmp, b"ok").unwrap();
        let tmp_str = tmp.to_string_lossy().into_owned();

        for i in 0..6000 {
            assert!(!file_exists(Some(&format!("{tmp_str}-missing-{i}.pdf"))));
        }
        assert!(file_cache_size() <= 5000);
        assert!(file_exists(Some(&tmp_str)));

        let _ = std::fs::remove_file(&tmp);
        clear_file_cache();
    }

    #[test]
    fn require_attachment_and_get_attachment() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert!(matches!(
            require_attachment(&db, "NOPE0001"),
            Err(CoreError::Http { status: 404, .. })
        ));
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified)
             VALUES('ATT00001', 'attachment', 'p.pdf', '{}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        insert_attachment_row(&db, "ATT00001", "imported_file", Some("application/pdf"), Some("attachments:a.pdf"), None)
            .unwrap();
        let row = get_attachment_with_base(&db, "ATT00001", Some("/vault")).unwrap().unwrap();
        assert_eq!(row.path.as_deref(), Some("/vault/a.pdf"));
    }
}
