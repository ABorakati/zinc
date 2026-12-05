//! Save targets as the Connector sees them: tree-view IDs `"L1"` and `"C<collectionKey>"` (`core/src/connector/targets.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::connector::state::ConnectorState;
use zn_base::error::CoreResult;
use zn_base::traits::SqlBackend;
use zn_db::db::collections::{get_collection, list_collections, Collection};
use zn_db::db::libraries::{get_library, library_of_collection, USER_LIBRARY};
use zn_db::db::tags::list_tags;

pub const LIBRARY_ID: i64 = 1;
pub const LIBRARY_TARGET: &str = "L1";
pub const LIBRARY_NAME: &str = "My Library";

/// The collection the UI currently has selected, or `None` (library / unfiled / trash / saved search / gone / group).
pub fn selected_collection(
    db: &dyn SqlBackend,
    state: &ConnectorState,
) -> CoreResult<Option<Collection>> {
    let s = state.get_selection();
    let Some(key) = s.key.as_deref() else {
        return Ok(None);
    };
    if s.kind != crate::connector::state::SelectionKind::Collection || key.is_empty() {
        return Ok(None);
    }
    let lib = library_of_collection(db, key)?;
    if lib.is_some_and(|l| l != USER_LIBRARY) {
        return Ok(None);
    }
    get_collection(db, key)
}

/// The name of the group library the UI has open when that is why saves go to My Library, else `None`.
pub fn group_selection(db: &dyn SqlBackend, state: &ConnectorState) -> CoreResult<Option<String>> {
    let s = state.get_selection();
    let Some(key) = s.key.as_deref() else {
        return Ok(None);
    };
    if s.kind != crate::connector::state::SelectionKind::Collection || key.is_empty() {
        return Ok(None);
    }
    let lib = library_of_collection(db, key)?;
    if let Some(l) = lib.filter(|&l| l != USER_LIBRARY) {
        let name = get_library(db, l)?
            .map(|g| g.name)
            .unwrap_or_else(|| "a group library".to_owned());
        Ok(Some(name))
    } else {
        Ok(None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetError {
    CollectionNotFound,
    InvalidTarget,
}

impl TargetError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CollectionNotFound => "COLLECTION_NOT_FOUND",
            Self::InvalidTarget => "INVALID_TARGET",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedTarget {
    Ok {
        collection_key: Option<String>,
        redirected: bool,
    },
    Err(TargetError),
}

/// Parse a target ID (`"L1"`, `"C<key>"`) sent by the extension.
pub fn resolve_target(db: &dyn SqlBackend, id: Option<&str>) -> CoreResult<ResolvedTarget> {
    let Some(id) = id else {
        return Ok(ResolvedTarget::Err(TargetError::InvalidTarget));
    };
    if id.len() < 2 {
        return Ok(ResolvedTarget::Err(TargetError::InvalidTarget));
    }
    if let Some(rest) = id.strip_prefix('L') {
        let _ = rest;
        return if id == LIBRARY_TARGET {
            Ok(ResolvedTarget::Ok {
                collection_key: None,
                redirected: false,
            })
        } else {
            Ok(ResolvedTarget::Err(TargetError::InvalidTarget))
        };
    }
    if let Some(key) = id.strip_prefix('C') {
        if get_collection(db, key)?.is_none() {
            return Ok(ResolvedTarget::Err(TargetError::CollectionNotFound));
        }
        // A group collection (e.g. one the UI had open): save to My Library rather than fail.
        let lib = library_of_collection(db, key)?;
        return if lib.is_some_and(|l| l != USER_LIBRARY) {
            Ok(ResolvedTarget::Ok {
                collection_key: None,
                redirected: true,
            })
        } else {
            Ok(ResolvedTarget::Ok {
                collection_key: Some(key.to_owned()),
                redirected: false,
            })
        };
    }
    Ok(ResolvedTarget::Err(TargetError::InvalidTarget))
}

pub fn target_id_for(collection_key: Option<&str>) -> String {
    match collection_key.filter(|s| !s.is_empty()) {
        Some(k) => format!("C{k}"),
        None => LIBRARY_TARGET.to_owned(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetEntry {
    pub id: String,
    pub name: String,
    pub files_editable: bool,
    pub level: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recent: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagEntry {
    pub tag: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectedCollectionResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    #[serde(rename = "libraryID")]
    pub library_id: i64,
    pub library_name: String,
    pub library_editable: bool,
    pub files_editable: bool,
    pub editable: bool,
    pub id: Option<String>,
    pub name: String,
    pub targets: Vec<TargetEntry>,
    pub tags: BTreeMap<String, Vec<TagEntry>>,
}

/// The body of `/connector/getSelectedCollection`: the selected target plus the library/collection tree and tags.
pub fn selected_collection_response(
    db: &dyn SqlBackend,
    state: &ConnectorState,
) -> CoreResult<SelectedCollectionResponse> {
    let sel = selected_collection(db, state)?;
    let all = list_collections(db, USER_LIBRARY)?;
    let all_keys: HashSet<&str> = all.iter().map(|c| c.key.as_str()).collect();
    let mut children: HashMap<Option<&str>, Vec<&Collection>> = HashMap::new();
    for c in &all {
        let p = c.parent_key.as_deref().filter(|pk| all_keys.contains(pk));
        children.entry(p).or_default().push(c);
    }

    let recent = state.recent_target_ids();
    let mut targets = vec![TargetEntry {
        id: LIBRARY_TARGET.to_owned(),
        name: LIBRARY_NAME.to_owned(),
        files_editable: true,
        level: 0,
        recent: recent.contains(LIBRARY_TARGET).then_some(true),
    }];

    fn walk<'a>(
        parent: Option<&'a str>,
        level: usize,
        children: &HashMap<Option<&'a str>, Vec<&'a Collection>>,
        recent: &HashSet<String>,
        seen: &mut HashSet<String>,
        targets: &mut Vec<TargetEntry>,
    ) {
        let Some(list) = children.get(&parent) else {
            return;
        };
        for c in list {
            if !seen.insert(c.key.clone()) {
                continue;
            }
            let id = format!("C{}", c.key);
            let is_recent = recent.contains(&id).then_some(true);
            targets.push(TargetEntry {
                id,
                name: c.name.clone(),
                files_editable: true,
                level,
                recent: is_recent,
            });
            walk(
                Some(c.key.as_str()),
                level + 1,
                children,
                recent,
                seen,
                targets,
            );
        }
    }

    let mut seen = HashSet::new();
    walk(None, 1, &children, &recent, &mut seen, &mut targets);

    let group = group_selection(db, state)?;
    let notice =
        group.map(|g| format!("\"{g}\" is a group library: items are saved to {LIBRARY_NAME}."));
    let mut tags = BTreeMap::new();
    let tag_list = list_tags(db, USER_LIBRARY)?
        .into_iter()
        .map(|t| TagEntry { tag: t.tag })
        .collect();
    tags.insert(LIBRARY_TARGET.to_owned(), tag_list);

    Ok(SelectedCollectionResponse {
        notice,
        library_id: LIBRARY_ID,
        library_name: LIBRARY_NAME.to_owned(),
        library_editable: true,
        files_editable: true,
        editable: true,
        id: sel.as_ref().map(|c| format!("C{}", c.key)),
        name: sel
            .as_ref()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| LIBRARY_NAME.to_owned()),
        targets,
        tags,
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod parity_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::connector::state::SelectionKind;
    use zn_base::traits::SqlValue;
    use zn_db::db::collections::{create_collection, CreateCollectionOptions};
    use zn_db::db::libraries::{upsert_group_library, GroupInfo};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    #[test]
    fn tree_and_target_resolution() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let state = ConnectorState::new();
        create_collection(
            &db,
            "Root",
            None,
            None,
            CreateCollectionOptions {
                key: Some("COLLAAA1".into()),
            },
        )
        .unwrap();
        create_collection(
            &db,
            "Sub",
            Some("COLLAAA1"),
            None,
            CreateCollectionOptions {
                key: Some("COLLAAA2".into()),
            },
        )
        .unwrap();

        let resp = selected_collection_response(&db, &state).unwrap();
        assert_eq!(resp.id, None);
        assert_eq!(resp.name, "My Library");
        assert_eq!(
            resp.targets
                .iter()
                .map(|t| (t.id.as_str(), t.level))
                .collect::<Vec<_>>(),
            vec![("L1", 0), ("CCOLLAAA1", 1), ("CCOLLAAA2", 2)]
        );

        state.set_selection(&serde_json::json!({ "kind": "collection", "key": "COLLAAA2" }));
        let resp2 = selected_collection_response(&db, &state).unwrap();
        assert_eq!(resp2.id.as_deref(), Some("CCOLLAAA2"));
        assert_eq!(resp2.name, "Sub");

        assert_eq!(
            resolve_target(&db, Some("L1")).unwrap(),
            ResolvedTarget::Ok {
                collection_key: None,
                redirected: false
            }
        );
        assert_eq!(
            resolve_target(&db, Some("CCOLLAAA1")).unwrap(),
            ResolvedTarget::Ok {
                collection_key: Some("COLLAAA1".into()),
                redirected: false
            }
        );
        assert_eq!(
            resolve_target(&db, Some("CNOSUCH12")).unwrap(),
            ResolvedTarget::Err(TargetError::CollectionNotFound)
        );
        assert_eq!(
            resolve_target(&db, Some("X")).unwrap(),
            ResolvedTarget::Err(TargetError::InvalidTarget)
        );

        let lib = upsert_group_library(
            &db,
            &GroupInfo {
                group_id: 777,
                name: "Read-only group".into(),
                editable: false,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap();
        db.execute(
            "INSERT INTO collections(key, name, library_id) VALUES('GROUPCOL1', 'Group coll', ?)",
            &[SqlValue::Integer(lib.id)],
        )
        .unwrap();
        state.set_selection(&serde_json::json!({ "kind": "collection", "key": "GROUPCOL1" }));
        assert_eq!(state.get_selection().kind, SelectionKind::Collection);
        let grp = selected_collection_response(&db, &state).unwrap();
        assert_eq!(grp.id, None);
        assert!(grp.notice.unwrap().contains("Read-only group"));
        assert!(!grp.targets.iter().any(|t| t.id == "CGROUPCOL1"));
        assert_eq!(
            resolve_target(&db, Some("CGROUPCOL1")).unwrap(),
            ResolvedTarget::Ok {
                collection_key: None,
                redirected: true
            }
        );
    }
}
