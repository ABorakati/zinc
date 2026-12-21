//! Libraries: My Library (id 1) and synced group libraries (`core/src/libraries.ts`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::keys::generate_key;
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};

/// My Library. Exists in every library file; rows that predate groups belong to it.
pub const USER_LIBRARY: i64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LibraryType {
    User,
    Group,
}

impl LibraryType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Group => "group",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Library {
    /// Local id (the `library` query parameter and the `library_id` column).
    pub id: i64,
    #[serde(rename = "type")]
    pub library_type: LibraryType,
    /// The group's id on zotero.org; absent for My Library.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<i64>,
    pub name: String,
    /// False for a group where this user may not edit.
    pub editable: bool,
    /// False when the group does not let this user change files.
    pub files_editable: bool,
    pub removed: bool,
}

const COLS: &str = "id, type, group_id, name, editable, files_editable, removed";

fn row_to_library(r: &SqlRow) -> CoreResult<Library> {
    let id = r
        .get_i64("id")
        .ok_or_else(|| CoreError::Sql("libraries row missing id".into()))?;
    let ty = match r.get_str("type") {
        Some("group") => LibraryType::Group,
        _ => LibraryType::User,
    };
    let group_id = r.get_i64("group_id");
    let name = r.get_str("name").unwrap_or("").to_owned();
    let editable = r.get_i64("editable").unwrap_or(0) != 0;
    let files_editable = r.get_i64("files_editable").unwrap_or(0) != 0;
    let removed = r.get_i64("removed").unwrap_or(0) != 0;
    Ok(Library {
        id,
        library_type: ty,
        group_id,
        name,
        editable,
        files_editable,
        removed,
    })
}

/// My Library first, then the groups by name.
pub fn list_libraries(db: &dyn SqlBackend, include_removed: bool) -> CoreResult<Vec<Library>> {
    let filter = if include_removed { "" } else { "WHERE removed = 0" };
    let sql = format!(
        "SELECT {COLS} FROM libraries {filter} ORDER BY (id = {USER_LIBRARY}) DESC, name COLLATE NOCASE, id"
    );
    let rows = db.query_rows(&sql, &[])?;
    rows.iter().map(row_to_library).collect()
}

pub fn get_library(db: &dyn SqlBackend, id: i64) -> CoreResult<Option<Library>> {
    let sql = format!("SELECT {COLS} FROM libraries WHERE id = ?");
    let rows = db.query_rows(&sql, &[SqlValue::Integer(id)])?;
    rows.first().map(row_to_library).transpose()
}

pub fn library_by_group_id(db: &dyn SqlBackend, group_id: i64) -> CoreResult<Option<Library>> {
    let sql = format!("SELECT {COLS} FROM libraries WHERE group_id = ?");
    let rows = db.query_rows(&sql, &[SqlValue::Integer(group_id)])?;
    rows.first().map(row_to_library).transpose()
}

/// Reads a `library` request value (query string or JSON body): absent means My Library.
/// Returns HTTP 400/404 for invalid or unknown ids.
pub fn resolve_library(db: &dyn SqlBackend, value: Option<&Value>) -> CoreResult<i64> {
    let id = match value {
        None | Some(Value::Null) => return Ok(USER_LIBRARY),
        Some(Value::String(s)) if s.is_empty() => return Ok(USER_LIBRARY),
        Some(Value::String(s)) => {
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(CoreError::http(400, "library must be a library id"));
            }
            s.parse::<i64>()
                .map_err(|_| CoreError::http(400, "library must be a library id"))?
        }
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                i
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f.fract() == 0.0 && f >= 1.0 && f <= i64::MAX as f64 {
                    f as i64
                } else {
                    return Err(CoreError::http(400, "library must be a library id"));
                }
            } else {
                return Err(CoreError::http(400, "library must be a library id"));
            }
        }
        Some(_) => return Err(CoreError::http(400, "library must be a library id")),
    };
    if id < 1 {
        return Err(CoreError::http(400, "library must be a library id"));
    }
    if get_library(db, id)?.is_none() {
        return Err(CoreError::http(404, "library not found"));
    }
    Ok(id)
}

pub fn resolve_library_str(db: &dyn SqlBackend, value: Option<&str>) -> CoreResult<i64> {
    match value {
        None => resolve_library(db, None),
        Some(s) => resolve_library(db, Some(&Value::String(s.to_owned()))),
    }
}

pub fn library_of_item(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<i64>> {
    let rows = db.query_rows(
        "SELECT library_id AS id FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("id")))
}

pub fn library_of_collection(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<i64>> {
    let rows = db.query_rows(
        "SELECT library_id AS id FROM collections WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("id")))
}

/// Returns HTTP 403 when the library is read-only for this user.
pub fn assert_writable(db: &dyn SqlBackend, library_id: i64) -> CoreResult<()> {
    if library_id == USER_LIBRARY {
        return Ok(());
    }
    let Some(l) = get_library(db, library_id)? else {
        return Err(CoreError::http(404, "library not found"));
    };
    if !l.editable {
        return Err(CoreError::http(403, format!("\"{}\" is a read-only library", l.name)));
    }
    Ok(())
}

/// Returns HTTP 403 when this user may not change files in the library.
pub fn assert_files_writable(db: &dyn SqlBackend, library_id: i64) -> CoreResult<()> {
    if library_id == USER_LIBRARY {
        return Ok(());
    }
    assert_writable(db, library_id)?;
    let l = get_library(db, library_id)?
        .ok_or_else(|| CoreError::http(404, "library not found"))?;
    if !l.files_editable {
        return Err(CoreError::http(
            403,
            format!("\"{}\" does not allow file changes", l.name),
        ));
    }
    Ok(())
}

/// `assert_files_writable` for the library an item lives in (missing item left for caller's 404).
pub fn assert_item_files_writable(db: &dyn SqlBackend, item_key: &str) -> CoreResult<()> {
    if let Some(lib) = library_of_item(db, item_key)? {
        assert_files_writable(db, lib)?;
    }
    Ok(())
}

/// `assert_writable` for the library an item lives in (missing item left for caller's 404).
pub fn assert_item_writable(db: &dyn SqlBackend, item_key: &str) -> CoreResult<()> {
    if let Some(lib) = library_of_item(db, item_key)? {
        assert_writable(db, lib)?;
    }
    Ok(())
}

fn local_uri_base(db: &dyn SqlBackend) -> CoreResult<String> {
    let rows = db.query_rows("SELECT value FROM meta WHERE name = 'library_key'", &[])?;
    let key = if let Some(k) = rows.first().and_then(|r| r.get_str("value")).filter(|s| !s.is_empty()) {
        k.to_owned()
    } else {
        let k = generate_key();
        db.execute(
            "INSERT INTO meta(name, value) VALUES('library_key', ?)",
            &[SqlValue::Text(k.clone())],
        )?;
        k
    };
    Ok(format!("http://zotero.org/users/local/{key}"))
}

/// The URI prefix Zotero uses for items of a library in relations and citations.
pub fn library_uri_base(db: &dyn SqlBackend, library_id: i64) -> CoreResult<String> {
    if library_id != USER_LIBRARY {
        if let Some(g) = get_library(db, library_id)?.and_then(|l| l.group_id) {
            return Ok(format!("http://zotero.org/groups/{g}"));
        }
    }
    if let Ok(rows) = db.query_rows("SELECT value FROM sync_state WHERE name = 'web_user_id'", &[]) {
        if let Some(uid) = rows.first().and_then(|r| r.get_str("value")) {
            if !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()) {
                return Ok(format!("http://zotero.org/users/{uid}"));
            }
        }
    }
    local_uri_base(db)
}

/// Every URI prefix an item of this library can be cited or related by (the canonical one first).
pub fn library_uri_bases(db: &dyn SqlBackend, library_id: i64) -> CoreResult<Vec<String>> {
    let base = library_uri_base(db, library_id)?;
    let mut out = vec![base];
    if library_id == USER_LIBRARY {
        let local = local_uri_base(db)?;
        if !out.contains(&local) {
            out.push(local);
        }
    }
    Ok(out)
}

pub fn item_uri(db: &dyn SqlBackend, library_id: i64, key: &str) -> CoreResult<String> {
    Ok(format!("{}/items/{key}", library_uri_base(db, library_id)?))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupOwner {
    pub owner_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
}

fn owner_meta_key(library_id: i64) -> String {
    format!("library_owner:{library_id}")
}

/// Reads the persisted owner metadata for a group library, if any.
pub fn get_library_owner(db: &dyn SqlBackend, library_id: i64) -> CoreResult<Option<GroupOwner>> {
    let rows = db.query_rows(
        "SELECT value FROM meta WHERE name = ?",
        &[SqlValue::Text(owner_meta_key(library_id))],
    )?;
    let Some(raw) = rows.first().and_then(|r| r.get_str("value")) else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    let owner: GroupOwner = serde_json::from_str(raw)?;
    Ok(Some(owner))
}

/// Persists owner metadata for a group library in `meta`.
pub fn set_library_owner(
    db: &dyn SqlBackend,
    library_id: i64,
    owner: &GroupOwner,
) -> CoreResult<()> {
    let raw = serde_json::to_string(owner)?;
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(owner_meta_key(library_id)), SqlValue::Text(raw)],
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupInfo {
    pub group_id: i64,
    pub name: String,
    pub editable: bool,
    pub files_editable: bool,
    pub version: i64,
}

/// Adds a group library or updates its name and permissions. A group that had been removed comes back.
pub fn upsert_group_library(db: &dyn SqlBackend, g: &GroupInfo) -> CoreResult<Library> {
    db.execute(
        "INSERT INTO libraries(type, group_id, name, editable, files_editable, group_version, removed) VALUES('group', ?, ?, ?, ?, ?, 0)
         ON CONFLICT(group_id) DO UPDATE SET name = excluded.name, editable = excluded.editable, files_editable = excluded.files_editable,
         group_version = excluded.group_version, removed = 0",
        &[
            SqlValue::Integer(g.group_id),
            SqlValue::Text(g.name.clone()),
            SqlValue::Integer(i64::from(g.editable)),
            SqlValue::Integer(i64::from(g.files_editable)),
            SqlValue::Integer(g.version),
        ],
    )?;
    library_by_group_id(db, g.group_id)?
        .ok_or_else(|| CoreError::Sql("upserted group library missing".into()))
}

/// Marks groups missing from the account's current list as removed.
pub fn mark_groups_removed(db: &dyn SqlBackend, present_group_ids: &[i64]) -> CoreResult<()> {
    let json_ids = serde_json::to_string(present_group_ids)?;
    db.execute(
        "UPDATE libraries SET removed = 1 WHERE type = 'group' AND removed = 0 AND group_id NOT IN (SELECT value FROM json_each(?))",
        &[SqlValue::Text(json_ids)],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryVersions {
    pub pull: i64,
    pub write: i64,
}

pub fn library_versions(db: &dyn SqlBackend, id: i64) -> CoreResult<LibraryVersions> {
    let rows = db.query_rows(
        "SELECT web_version AS pull, web_write_version AS write FROM libraries WHERE id = ?",
        &[SqlValue::Integer(id)],
    )?;
    Ok(rows
        .first()
        .map(|r| LibraryVersions {
            pull: r.get_i64("pull").unwrap_or(0),
            write: r.get_i64("write").unwrap_or(0),
        })
        .unwrap_or(LibraryVersions { pull: 0, write: 0 }))
}

pub fn set_library_versions(
    db: &dyn SqlBackend,
    id: i64,
    pull: Option<i64>,
    write: Option<i64>,
) -> CoreResult<()> {
    if let Some(p) = pull {
        db.execute(
            "UPDATE libraries SET web_version = ? WHERE id = ?",
            &[SqlValue::Integer(p), SqlValue::Integer(id)],
        )?;
    }
    if let Some(w) = write {
        db.execute(
            "UPDATE libraries SET web_write_version = ? WHERE id = ?",
            &[SqlValue::Integer(w), SqlValue::Integer(id)],
        )?;
    }
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::db::rusqlite_backend::RusqliteBackend;

    fn open_mem() -> RusqliteBackend {
        RusqliteBackend::open_library(":memory:").unwrap()
    }

    fn http_status<T>(res: CoreResult<T>) -> Option<u16> {
        match res {
            Err(CoreError::Http { status, .. }) => Some(status),
            _ => None,
        }
    }

    #[test]
    fn libraries_added_renamed_hidden_and_resolved() {
        let db = open_mem();
        let names = |inc: bool| -> Vec<String> {
            list_libraries(&db, inc)
                .unwrap()
                .into_iter()
                .map(|l| l.name)
                .collect()
        };
        assert_eq!(names(false), vec!["My Library"]);

        let g = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 100,
                name: "Lab".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        assert!(g.id > 1);
        assert_eq!(names(false), vec!["My Library", "Lab"]);

        upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 100,
                name: "Lab renamed".into(),
                editable: false,
                files_editable: false,
                version: 2,
            },
        )
        .unwrap();
        let fetched = get_library(&db, g.id).unwrap().unwrap();
        assert_eq!(fetched.name, "Lab renamed");
        assert!(!fetched.editable);
        assert_eq!(fetched.group_id, Some(100));
        assert_eq!(fetched.library_type, LibraryType::Group);

        mark_groups_removed(&db, &[]).unwrap();
        assert_eq!(names(false), vec!["My Library"]);
        assert_eq!(names(true).len(), 2);

        upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 100,
                name: "Lab".into(),
                editable: true,
                files_editable: true,
                version: 3,
            },
        )
        .unwrap();
        assert_eq!(names(false).len(), 2);

        assert_eq!(resolve_library(&db, None).unwrap(), USER_LIBRARY);
        assert_eq!(
            resolve_library_str(&db, Some(&g.id.to_string())).unwrap(),
            g.id
        );
        assert_eq!(http_status(resolve_library_str(&db, Some("abc"))), Some(400));
        assert_eq!(
            http_status(resolve_library(&db, Some(&Value::from(9999)))),
            Some(404)
        );
    }

    #[test]
    fn writable_checks_and_uris() {
        let db = open_mem();
        let g = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 200,
                name: "ReadOnly".into(),
                editable: false,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap();
        assert!(assert_writable(&db, USER_LIBRARY).is_ok());
        assert_eq!(http_status(assert_writable(&db, g.id)), Some(403));

        let g_meta_only = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 201,
                name: "NoFiles".into(),
                editable: true,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap();
        assert!(assert_writable(&db, g_meta_only.id).is_ok());
        assert_eq!(http_status(assert_files_writable(&db, g_meta_only.id)), Some(403));

        let uri = item_uri(&db, g.id, "ABCD1234").unwrap();
        assert_eq!(uri, "http://zotero.org/groups/200/items/ABCD1234");
        let local = item_uri(&db, USER_LIBRARY, "ABCD1234").unwrap();
        assert!(local.starts_with("http://zotero.org/users/local/"));
        assert!(local.ends_with("/items/ABCD1234"));

        set_library_versions(&db, g.id, Some(10), Some(5)).unwrap();
        assert_eq!(
            library_versions(&db, g.id).unwrap(),
            LibraryVersions { pull: 10, write: 5 }
        );
    }

    #[test]
    fn group_owner_roundtrip_and_updates() {
        let db = open_mem();
        let g1 = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 300,
                name: "Alpha".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        let g2 = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 301,
                name: "Beta".into(),
                editable: false,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap();

        assert_eq!(get_library_owner(&db, USER_LIBRARY).unwrap(), None);
        assert_eq!(get_library_owner(&db, g1.id).unwrap(), None);

        let owner1 = GroupOwner {
            owner_id: 42,
            owner_name: Some("alice".into()),
        };
        set_library_owner(&db, g1.id, &owner1).unwrap();
        assert_eq!(get_library_owner(&db, g1.id).unwrap(), Some(owner1));
        assert_eq!(get_library_owner(&db, g2.id).unwrap(), None);

        let owner1_updated = GroupOwner {
            owner_id: 99,
            owner_name: None,
        };
        set_library_owner(&db, g1.id, &owner1_updated).unwrap();
        assert_eq!(get_library_owner(&db, g1.id).unwrap(), Some(owner1_updated));

        let owner2 = GroupOwner {
            owner_id: 7,
            owner_name: Some("bob".into()),
        };
        set_library_owner(&db, g2.id, &owner2).unwrap();
        assert_eq!(get_library_owner(&db, g2.id).unwrap(), Some(owner2));
        assert_eq!(
            get_library_owner(&db, g1.id).unwrap().map(|o| o.owner_id),
            Some(99)
        );
    }
}
