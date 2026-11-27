//! Target library reference (`My Library` vs. a group) and per-library version watermarks.
//!
//! Exact Rust port of `core/src/websync/library.ts`.

use zn_db::db::libraries::{library_versions, set_library_versions, USER_LIBRARY};
use zn_base::error::CoreResult;
use zn_base::traits::SqlBackend;
use crate::websync::state::{get_state, set_state};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryRef {
    /// Local library id (`libraries.id`; `1` = My Library).
    pub id: i64,
    /// URL prefix on zotero.org: `"/users/<userId>"` or `"/groups/<groupId>"`.
    pub prefix: String,
}

pub fn user_ref(user_id: i64) -> LibraryRef {
    LibraryRef {
        id: USER_LIBRARY,
        prefix: format!("/users/{user_id}"),
    }
}

pub fn group_ref(library_id: i64, group_id: i64) -> LibraryRef {
    LibraryRef {
        id: library_id,
        prefix: format!("/groups/{group_id}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebVersions {
    /// Library version of the last completed pull.
    pub pull: i64,
    /// Library version to send as `If-Unmodified-Since-Version` with the next write.
    pub write: i64,
}

pub fn web_versions(db: &dyn SqlBackend, library_id: i64) -> CoreResult<WebVersions> {
    if library_id != USER_LIBRARY {
        let v = library_versions(db, library_id)?;
        return Ok(WebVersions {
            pull: v.pull,
            write: if v.write != 0 { v.write } else { v.pull },
        });
    }
    let pull = get_state(db, "web_library_version")?
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let w = get_state(db, "web_write_version")?;
    let write = match w {
        None => pull,
        Some(s) => s.parse::<i64>().unwrap_or(0),
    };
    Ok(WebVersions { pull, write })
}

pub fn set_web_versions(
    db: &dyn SqlBackend,
    library_id: i64,
    pull: Option<i64>,
    write: Option<i64>,
) -> CoreResult<()> {
    if library_id != USER_LIBRARY {
        return set_library_versions(db, library_id, pull, write);
    }
    if let Some(p) = pull {
        set_state(db, "web_library_version", Some(&p.to_string()))?;
    }
    if let Some(w) = write {
        set_state(db, "web_write_version", Some(&w.to_string()))?;
    }
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::libraries::{upsert_group_library, GroupInfo};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    #[test]
    fn user_and_group_versions_roundtrip() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert_eq!(web_versions(&db, USER_LIBRARY).unwrap(), WebVersions { pull: 0, write: 0 });
        set_web_versions(&db, USER_LIBRARY, Some(12), None).unwrap();
        assert_eq!(web_versions(&db, USER_LIBRARY).unwrap(), WebVersions { pull: 12, write: 12 });
        set_web_versions(&db, USER_LIBRARY, None, Some(15)).unwrap();
        assert_eq!(web_versions(&db, USER_LIBRARY).unwrap(), WebVersions { pull: 12, write: 15 });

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
        set_web_versions(&db, g.id, Some(7), None).unwrap();
        assert_eq!(web_versions(&db, g.id).unwrap(), WebVersions { pull: 7, write: 7 });
        set_web_versions(&db, g.id, None, Some(9)).unwrap();
        assert_eq!(web_versions(&db, g.id).unwrap(), WebVersions { pull: 7, write: 9 });
    }
}
