//! Zotero library import into an existing Zinc library.
//!
//! `import_zotero` (zotero.rs) builds a fresh library file. This module stages the same import in memory and merges it
//! into a library that may already hold items, without touching anything that is already there. Differences from a plain
//! `INSERT OR IGNORE` merge:
//! - linked and stored files resolve like the fresh import (base attachment path from the Zotero profile, storage-folder
//!   renames, fallback search by file name and title),
//! - Zotero's coloured tags land in the library's tag colours (colours already set here win),
//! - an attachment that exists here without a working file path picks up the path the import found
//!   (re-importing after fixing the base attachment path repairs the links).

use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_base::util::platform_dirs::{DirInput, zotero_profiles_dir};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::{find_base_attachment_path, resolve_path_native};
use zn_search::search::fts::rebuild_search_index;

use crate::import::resolve_files::default_search_roots;
use crate::import::zotero::{
    ImportProgress, ImportReport, TagColor, import_zotero_native, snapshot_zotero_db,
};

#[derive(Debug, Clone, Default)]
pub struct LiveImportOptions {
    /// Overrides the base attachment path read from the Zotero profile.
    pub base_attachment_path: Option<String>,
    /// Overrides the Zotero profiles folder (where `prefs.js` lives).
    pub profiles_dir: Option<String>,
    /// `None` = default search roots, `Some(vec)` = explicit roots.
    pub search_roots: Option<Vec<String>>,
    pub disable_fallback_search: bool,
    /// Allow title-based file matching (default true).
    pub fuzzy_match: Option<bool>,
}

/// What the merge actually wrote into the library (rows that already existed are not counted).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeCounts {
    pub items: usize,
    pub collections: usize,
    pub collection_items: usize,
    pub item_tags: usize,
    pub attachments: usize,
    pub annotations: usize,
    pub fulltext: usize,
    /// Existing attachments whose missing file path was filled in.
    pub relinked_attachments: usize,
    pub tag_colors_added: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveImportReport {
    /// What the importer read from Zotero.
    pub report: ImportReport,
    /// What ended up in the library.
    pub merged: MergeCounts,
}

fn read_meta_tag_colors(db: &dyn SqlBackend) -> CoreResult<Vec<TagColor>> {
    let rows = db.query_rows("SELECT value FROM meta WHERE name = 'tagColors'", &[])?;
    Ok(rows
        .first()
        .and_then(|r| r.get_str("value"))
        .and_then(|raw| serde_json::from_str::<Vec<TagColor>>(raw).ok())
        .unwrap_or_default())
}

/// Appends colours for tags that have none yet and renumbers positions. Returns how many were added.
pub fn merge_tag_colors(db: &dyn SqlBackend, incoming: &[TagColor]) -> CoreResult<usize> {
    if incoming.is_empty() {
        return Ok(0);
    }
    let mut current = read_meta_tag_colors(db)?;
    let mut added = 0;
    for c in incoming {
        if current.iter().any(|e| e.name == c.name) {
            continue;
        }
        let position = current.len();
        current.push(TagColor {
            name: c.name.clone(),
            color: c.color.clone(),
            position,
        });
        added += 1;
    }
    if added > 0 {
        db.execute(
            "INSERT INTO meta(name, value) VALUES('tagColors', ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            &[SqlValue::Text(serde_json::to_string(&current)?)],
        )?;
    }
    Ok(added)
}

/// Copies every staged row into `dst`; returns how many were new there.
fn copy_rows(
    staging: &dyn SqlBackend,
    dst: &dyn SqlBackend,
    select_sql: &str,
    insert_sql: &str,
    columns: &[&str],
) -> CoreResult<usize> {
    let mut inserted = 0;
    for r in staging.query_rows(select_sql, &[])? {
        let params: Vec<SqlValue> = columns
            .iter()
            .map(|c| r.get(c).cloned().unwrap_or(SqlValue::Null))
            .collect();
        inserted += dst.execute(insert_sql, &params)?;
    }
    Ok(inserted)
}

fn merge_rows(staging: &dyn SqlBackend, dst: &dyn SqlBackend) -> CoreResult<MergeCounts> {
    let collections = copy_rows(
        staging,
        dst,
        "SELECT key, name, parent_key, version FROM collections",
        "INSERT OR IGNORE INTO collections(key, name, parent_key, version) VALUES(?, ?, ?, ?)",
        &["key", "name", "parent_key", "version"],
    )?;
    let items = copy_rows(
        staging,
        dst,
        "SELECT key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, version FROM items",
        "INSERT OR IGNORE INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, version)
         VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            "key",
            "item_type",
            "parent_key",
            "title",
            "creators_summary",
            "year",
            "publication",
            "data",
            "date_added",
            "date_modified",
            "deleted",
            "version",
        ],
    )?;
    let collection_items = copy_rows(
        staging,
        dst,
        "SELECT collection_key, item_key FROM collection_items",
        "INSERT OR IGNORE INTO collection_items(collection_key, item_key) VALUES(?, ?)",
        &["collection_key", "item_key"],
    )?;
    let item_tags = copy_rows(
        staging,
        dst,
        "SELECT item_key, tag, type FROM item_tags",
        "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, ?)",
        &["item_key", "tag", "type"],
    )?;

    // Attachments: new rows are inserted. An existing row without a working file picks up the resolved path.
    let mut attachments = 0;
    let mut relinked_attachments = 0;
    for r in staging.query_rows(
        "SELECT item_key, link_mode, content_type, path, url FROM attachments",
        &[],
    )? {
        let params: Vec<SqlValue> = ["item_key", "link_mode", "content_type", "path", "url"]
            .iter()
            .map(|c| r.get(c).cloned().unwrap_or(SqlValue::Null))
            .collect();
        let inserted = dst.execute(
            "INSERT OR IGNORE INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, ?, ?, ?)",
            &params,
        )?;
        if inserted > 0 {
            attachments += 1;
            continue;
        }
        if r.get_str("link_mode") == Some("linked_url") {
            continue;
        }
        let Some(found) = r
            .get_str("path")
            .filter(|p| !p.is_empty() && Path::new(p).exists())
        else {
            continue;
        };
        let key = r.get_str("item_key").unwrap_or("");
        let current = dst.query_rows(
            "SELECT path FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?;
        let Some(current) = current.first() else {
            continue;
        };
        let current_path = current.get_str("path").unwrap_or("");
        if current_path == found || (!current_path.is_empty() && Path::new(current_path).exists()) {
            continue;
        }
        dst.execute(
            "UPDATE attachments SET path = ? WHERE item_key = ?",
            &[
                SqlValue::Text(found.to_owned()),
                SqlValue::Text(key.to_owned()),
            ],
        )?;
        relinked_attachments += 1;
    }

    let annotations = copy_rows(
        staging,
        dst,
        "SELECT key, attachment_key, data, date_modified FROM annotations",
        "INSERT OR IGNORE INTO annotations(key, attachment_key, data, date_modified) VALUES(?, ?, ?, ?)",
        &["key", "attachment_key", "data", "date_modified"],
    )?;
    let fulltext = copy_rows(
        staging,
        dst,
        "SELECT attachment_key, content, source, indexed_at FROM fulltext",
        "INSERT OR IGNORE INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, ?, ?)",
        &["attachment_key", "content", "source", "indexed_at"],
    )?;

    let tag_colors_added = merge_tag_colors(dst, &read_meta_tag_colors(staging)?)?;
    Ok(MergeCounts {
        items,
        collections,
        collection_items,
        item_tags,
        attachments,
        annotations,
        fulltext,
        relinked_attachments,
        tag_colors_added,
    })
}

/// Merges a staged import (the schema `import_zotero_backends` writes) into `dst` in one transaction.
/// Rows that already exist in `dst` stay as they are. The caller rebuilds the search index.
pub fn merge_staged_library(
    staging: &dyn SqlBackend,
    dst: &dyn SqlBackend,
) -> CoreResult<MergeCounts> {
    dst.execute_batch("BEGIN; PRAGMA defer_foreign_keys = ON;")?;
    match merge_rows(staging, dst) {
        Ok(counts) => {
            dst.commit()?;
            Ok(counts)
        }
        Err(e) => {
            let _ = dst.rollback();
            Err(e)
        }
    }
}

/// Imports the Zotero data directory `zotero_dir` (the folder holding `zotero.sqlite` and `storage/`) into `dst`.
/// `zotero.sqlite` is only read from a snapshot, never opened for writing.
pub fn import_zotero_into_library(
    dst: &dyn SqlBackend,
    zotero_dir: &str,
    opts: &LiveImportOptions,
    on_progress: Option<&dyn Fn(&ImportProgress)>,
) -> CoreResult<LiveImportReport> {
    let started = Instant::now();
    let zotero_dir = resolve_path_native(zotero_dir);
    let profiles_dir = opts
        .profiles_dir
        .clone()
        .unwrap_or_else(|| zotero_profiles_dir(&DirInput::default()));
    let base_attach = opts
        .base_attachment_path
        .clone()
        .or_else(|| find_base_attachment_path(Some(&profiles_dir)));
    let fuzzy = opts.fuzzy_match.unwrap_or(true);
    let roots = if opts.disable_fallback_search {
        None
    } else {
        Some(opts.search_roots.clone().unwrap_or_else(|| {
            default_search_roots(Some(&zotero_dir), base_attach.as_deref(), None)
        }))
    };

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let work_dir = std::env::temp_dir().join(format!(
        "zotero-next-live-import-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&work_dir).map_err(|e| CoreError::Io(e.to_string()))?;

    let progress = |phase: &str, message: &str| {
        if let Some(cb) = on_progress {
            cb(&ImportProgress {
                phase: phase.to_owned(),
                done: None,
                total: None,
                message: Some(message.to_owned()),
            });
        }
    };

    let outcome = (|| -> CoreResult<LiveImportReport> {
        progress("snapshot", "snapshotting zotero.sqlite");
        let (snap_path, snap_method) = snapshot_zotero_db(&zotero_dir, &work_dir)?;
        let src = RusqliteBackend::open_file(&snap_path)?;
        let staging = RusqliteBackend::open_in_memory()?;
        let mut report = import_zotero_native(
            &src,
            &staging,
            &zotero_dir,
            base_attach.as_deref(),
            snap_method,
            fuzzy,
            roots,
            on_progress,
        )?;
        progress("merge", "adding items to the library");
        let merged = merge_staged_library(&staging, dst)?;
        rebuild_search_index(dst)?;
        report.duration_ms = started.elapsed().as_millis() as u64;
        Ok(LiveImportReport { report, merged })
    })();

    let _ = std::fs::remove_dir_all(&work_dir);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::zotero::tests::{TempDir, build_zotero_fixture};

    fn attachment_path(db: &dyn SqlBackend, key: &str) -> Option<String> {
        db.query_rows(
            "SELECT path FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap()
        .first()
        .and_then(|r| r.get_str("path").map(str::to_owned))
    }

    #[test]
    fn live_import_merges_tag_colors_and_relinks_on_reimport() {
        let tmp = TempDir::new("zn-zlive");
        let (zdir, base, _target) = build_zotero_fixture(&tmp.0);
        let profiles = tmp.0.join("profiles").to_string_lossy().into_owned();

        let dst = RusqliteBackend::open_library(":memory:").unwrap();
        dst.execute(
            "INSERT INTO meta(name, value) VALUES('tagColors', ?)",
            &[SqlValue::Text(
                r##"[{"name":"ml","color":"#00FF00","position":0}]"##.to_owned(),
            )],
        )
        .unwrap();

        // No base attachment path and no fallback search: the linked file cannot be found.
        let first = import_zotero_into_library(
            &dst,
            &zdir,
            &LiveImportOptions {
                profiles_dir: Some(profiles.clone()),
                disable_fallback_search: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(first.merged.items, 6);
        assert_eq!(first.merged.attachments, 3);
        assert_eq!(first.report.missing_files.total, 2);
        assert_eq!(attachment_path(&dst, "LINK0001"), None);
        let stored = attachment_path(&dst, "ATT00001").unwrap();
        assert!(Path::new(&stored).exists());

        // Existing colours win, new ones are appended.
        assert_eq!(first.merged.tag_colors_added, 1);
        assert_eq!(
            read_meta_tag_colors(&dst).unwrap(),
            vec![
                TagColor {
                    name: "ml".into(),
                    color: "#00FF00".into(),
                    position: 0
                },
                TagColor {
                    name: "Starred".into(),
                    color: "#FFD400".into(),
                    position: 1
                },
            ]
        );

        // Importing again with the base attachment path adds no items but fixes the linked file.
        let second = import_zotero_into_library(
            &dst,
            &zdir,
            &LiveImportOptions {
                profiles_dir: Some(profiles),
                base_attachment_path: Some(base),
                disable_fallback_search: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(second.merged.items, 0);
        assert_eq!(second.merged.attachments, 0);
        assert_eq!(second.merged.relinked_attachments, 1);
        assert_eq!(second.merged.tag_colors_added, 0);
        let linked = attachment_path(&dst, "LINK0001").unwrap();
        assert!(Path::new(&linked).exists());
        assert_eq!(attachment_path(&dst, "ATT00002"), None);
        assert_eq!(attachment_path(&dst, "ATT00001").unwrap(), stored);
    }
}
