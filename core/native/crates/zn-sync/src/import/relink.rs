//! Re-resolve attachment files for an existing library without re-importing (`core/scripts/relink-files.ts`).
//!
//! Only `attachments.path` changes, and only for rows whose file is currently unresolved (path empty, or pointing at a
//! file that no longer exists). Ambiguous matches are skipped, never guessed. The search lists directories only, so
//! cloud-only placeholders (OneDrive) are never downloaded.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_base::util::platform_dirs::{DirInput, join_path, zotero_profiles_dir};
use zn_db::files::storage::find_base_attachment_path;

use crate::import::resolve_files::{
    FileSpec, NativeFileResolver, default_search_roots, zotero_raw_path_filename,
};

#[derive(Debug, Clone, Default)]
pub struct RelinkOptions {
    /// Zotero data directory (holds `storage/`).
    pub zotero_dir: String,
    /// Overrides the base attachment path read from the Zotero profile.
    pub base_attachment_path: Option<String>,
    /// Overrides the Zotero profiles folder (where `prefs.js` lives).
    pub profiles_dir: Option<String>,
    /// Folders searched before the default ones.
    pub extra_roots: Vec<String>,
    /// Search only `extra_roots` (no base attachment path, storage folder, Documents or Downloads).
    pub skip_default_roots: bool,
    /// Allow title-based matching (default true).
    pub fuzzy_match: Option<bool>,
    /// Write the new paths. Without it the report only lists what would change.
    pub apply: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelinkUpdate {
    pub key: String,
    pub path: String,
    /// How the file was found: `canonical`, `storage-dir`, `exact`, `normalized`, `title` or `md5`.
    pub how: String,
    pub was: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelinkUnresolved {
    pub key: String,
    pub filename: Option<String>,
    pub link_mode: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelinkReport {
    pub rows: usize,
    pub already_ok: usize,
    pub to_update: usize,
    /// `found:<how>` / `unresolved` / `no filename recorded` -> count.
    pub by: BTreeMap<String, usize>,
    pub updates: Vec<RelinkUpdate>,
    pub unresolved: Vec<RelinkUnresolved>,
    pub applied: bool,
}

pub fn relink_attachments(
    db: &dyn SqlBackend,
    opts: &RelinkOptions,
    on_progress: Option<&dyn Fn(&str)>,
) -> CoreResult<RelinkReport> {
    let storage_dir = join_path(&opts.zotero_dir, &["storage"]);
    let profiles_dir = opts
        .profiles_dir
        .clone()
        .unwrap_or_else(|| zotero_profiles_dir(&DirInput::default()));
    let base_attach = opts
        .base_attachment_path
        .clone()
        .or_else(|| find_base_attachment_path(Some(&profiles_dir)));
    let fuzzy = opts.fuzzy_match.unwrap_or(true);

    let mut roots = opts.extra_roots.clone();
    if !opts.skip_default_roots {
        roots.extend(default_search_roots(
            Some(&opts.zotero_dir),
            base_attach.as_deref(),
            None,
        ));
    }
    let mut resolver =
        NativeFileResolver::new(&storage_dir, base_attach.as_deref(), fuzzy, Some(roots));

    let rows = db.query_rows(
        "SELECT a.item_key, a.link_mode, a.path, i.data, p.title AS parent_title, p.creators_summary AS parent_author
         FROM attachments a JOIN items i ON i.key = a.item_key LEFT JOIN items p ON p.key = i.parent_key
         WHERE a.link_mode <> 'linked_url'",
        &[],
    )?;

    let mut report = RelinkReport {
        rows: rows.len(),
        already_ok: 0,
        to_update: 0,
        by: BTreeMap::new(),
        updates: Vec::new(),
        unresolved: Vec::new(),
        applied: false,
    };
    let bump = |by: &mut BTreeMap<String, usize>, k: String| {
        *by.entry(k).or_insert(0) += 1;
    };

    for r in &rows {
        let key = r.get_str("item_key").unwrap_or("").to_owned();
        let link_mode = r.get_str("link_mode").unwrap_or("").to_owned();
        let was = r.get_str("path").map(str::to_owned);
        if was
            .as_deref()
            .is_some_and(|p| !p.is_empty() && Path::new(p).exists())
        {
            report.already_ok += 1;
            continue;
        }
        let data: Value = r
            .get_str("data")
            .and_then(|d| serde_json::from_str(d).ok())
            .unwrap_or(Value::Null);
        // Raw Zotero path: linked files keep it in data.path, imported files only keep the file name.
        let raw_path: Option<String> = match data.get("path").and_then(Value::as_str) {
            Some(p) => Some(p.to_owned()),
            None => data
                .get("filename")
                .and_then(Value::as_str)
                .filter(|f| !f.is_empty())
                .map(|f| format!("storage:{f}")),
        }
        .filter(|p| !p.is_empty());
        let Some(raw_path) = raw_path else {
            bump(&mut report.by, "no filename recorded".to_owned());
            report.unresolved.push(RelinkUnresolved {
                key,
                filename: None,
                link_mode,
            });
            continue;
        };
        let filename = zotero_raw_path_filename(Some(raw_path.as_str()));
        let spec = FileSpec {
            key: key.clone(),
            filename: filename.clone(),
            md5: data
                .get("md5")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .map(str::to_owned),
            parent_title: r.get_str("parent_title").map(str::to_owned),
            parent_author: r.get_str("parent_author").map(str::to_owned),
        };
        match resolver.resolve(&spec, Some(raw_path.as_str()), &|| {
            if let Some(cb) = on_progress {
                cb("indexing fallback file locations");
            }
        }) {
            Some(m) => {
                let how = m.how.as_str().to_owned();
                bump(&mut report.by, format!("found:{how}"));
                report.updates.push(RelinkUpdate {
                    key,
                    path: m.path,
                    how,
                    was,
                });
            }
            None => {
                bump(&mut report.by, "unresolved".to_owned());
                report.unresolved.push(RelinkUnresolved {
                    key,
                    filename,
                    link_mode,
                });
            }
        }
    }
    report.to_update = report.updates.len();

    if opts.apply && !report.updates.is_empty() {
        db.begin_transaction()?;
        let written = (|| -> CoreResult<()> {
            for u in &report.updates {
                db.execute(
                    "UPDATE attachments SET path = ? WHERE item_key = ?",
                    &[
                        SqlValue::Text(u.path.clone()),
                        SqlValue::Text(u.key.clone()),
                    ],
                )?;
            }
            Ok(())
        })();
        match written {
            Ok(()) => db.commit()?,
            Err(e) => {
                let _ = db.rollback();
                return Err(e);
            }
        }
        report.applied = true;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::zotero::tests::TempDir;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    fn insert_item(
        db: &RusqliteBackend,
        key: &str,
        parent: Option<&str>,
        item_type: &str,
        title: &str,
        data: &str,
    ) {
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified)
             VALUES(?, ?, ?, ?, ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(item_type.to_owned()),
                parent
                    .map(|p| SqlValue::Text(p.to_owned()))
                    .unwrap_or(SqlValue::Null),
                SqlValue::Text(title.to_owned()),
                SqlValue::Text(data.to_owned()),
            ],
        )
        .unwrap();
    }

    fn insert_attachment(db: &RusqliteBackend, key: &str, link_mode: &str, path: Option<&str>) {
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, 'application/pdf', ?, NULL)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(link_mode.to_owned()),
                path.map(|p| SqlValue::Text(p.to_owned())).unwrap_or(SqlValue::Null),
            ],
        )
        .unwrap();
    }

    fn stored_path(db: &RusqliteBackend, key: &str) -> Option<String> {
        db.query_rows(
            "SELECT path FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap()[0]
            .get_str("path")
            .map(str::to_owned)
    }

    #[test]
    fn relink_fills_unresolved_paths_only_when_applied() {
        let tmp = TempDir::new("zn-relink");
        let zdir = tmp.0.join("Zotero");
        let base = tmp.0.join("base");
        std::fs::create_dir_all(zdir.join("storage").join("STORED01")).unwrap();
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(
            zdir.join("storage").join("STORED01").join("paper.pdf"),
            b"%PDF",
        )
        .unwrap();
        std::fs::write(base.join("linked.pdf"), b"%PDF").unwrap();
        let fine = tmp.0.join("fine.pdf");
        std::fs::write(&fine, b"%PDF").unwrap();
        let fine_path = fine.to_string_lossy().into_owned();

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        insert_item(
            &db,
            "PARENT01",
            None,
            "journalArticle",
            "A paper",
            r#"{"key":"PARENT01","itemType":"journalArticle"}"#,
        );
        insert_item(
            &db,
            "STORED01",
            Some("PARENT01"),
            "attachment",
            "paper",
            r#"{"filename":"paper.pdf","linkMode":"imported_file"}"#,
        );
        insert_item(
            &db,
            "LINKED01",
            Some("PARENT01"),
            "attachment",
            "linked",
            r#"{"path":"attachments:linked.pdf","linkMode":"linked_file"}"#,
        );
        insert_item(
            &db,
            "GONE0001",
            Some("PARENT01"),
            "attachment",
            "gone",
            r#"{"filename":"gone.pdf","linkMode":"imported_file"}"#,
        );
        insert_item(
            &db,
            "BARE0001",
            Some("PARENT01"),
            "attachment",
            "bare",
            r#"{"linkMode":"imported_file"}"#,
        );
        insert_item(
            &db,
            "FINE0001",
            Some("PARENT01"),
            "attachment",
            "fine",
            r#"{"filename":"fine.pdf","linkMode":"imported_file"}"#,
        );
        insert_attachment(&db, "STORED01", "imported_file", None);
        insert_attachment(
            &db,
            "LINKED01",
            "linked_file",
            Some("C:/moved/away/linked.pdf"),
        );
        insert_attachment(&db, "GONE0001", "imported_file", None);
        insert_attachment(&db, "BARE0001", "imported_file", None);
        insert_attachment(&db, "FINE0001", "imported_file", Some(&fine_path));

        let opts = |apply: bool| RelinkOptions {
            zotero_dir: zdir.to_string_lossy().into_owned(),
            base_attachment_path: Some(base.to_string_lossy().into_owned()),
            profiles_dir: Some(tmp.0.join("profiles").to_string_lossy().into_owned()),
            skip_default_roots: true,
            fuzzy_match: Some(false),
            apply,
            ..Default::default()
        };

        let dry = relink_attachments(&db, &opts(false), None).unwrap();
        assert_eq!(dry.rows, 5);
        assert_eq!(dry.already_ok, 1);
        assert_eq!(dry.to_update, 2);
        assert!(!dry.applied);
        assert_eq!(dry.by.get("found:canonical"), Some(&2));
        assert_eq!(dry.by.get("unresolved"), Some(&1));
        assert_eq!(dry.by.get("no filename recorded"), Some(&1));
        assert_eq!(dry.unresolved.len(), 2);
        assert_eq!(stored_path(&db, "STORED01"), None);

        let applied = relink_attachments(&db, &opts(true), None).unwrap();
        assert!(applied.applied);
        let stored = stored_path(&db, "STORED01").unwrap();
        assert!(Path::new(&stored).exists());
        let linked = stored_path(&db, "LINKED01").unwrap();
        assert!(Path::new(&linked).exists());
        assert_eq!(stored_path(&db, "GONE0001"), None);
        assert_eq!(
            stored_path(&db, "FINE0001").as_deref(),
            Some(fine_path.as_str())
        );

        let again = relink_attachments(&db, &opts(true), None).unwrap();
        assert_eq!(again.already_ok, 3);
        assert_eq!(again.to_update, 0);
        assert!(!again.applied);
    }
}
