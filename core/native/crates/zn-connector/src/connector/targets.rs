//! Save targets as the Connector sees them: tree-view IDs `"L<library>"` and `"C<collectionKey>"` (`core/src/connector/targets.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::connector::state::{ConnectorState, SelectionKind, UiSelection};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::SqlBackend;
use zn_db::db::collections::{get_collection, list_collections, Collection};
use zn_db::db::libraries::{get_library, library_of_collection, list_libraries, Library, USER_LIBRARY};
use zn_db::db::tags::list_tags;

pub const LIBRARY_NAME: &str = "My Library";

/// Where a save goes: a library, and a collection in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveTarget {
    pub library: Library,
    pub collection: Option<Collection>,
}

impl SaveTarget {
    pub fn id(&self) -> String {
        target_id_for(self.library.id, self.collection.as_ref().map(|c| c.key.as_str()))
    }

    pub fn collection_key(&self) -> Option<&str> {
        self.collection.as_ref().map(|c| c.key.as_str())
    }
}

fn takes_items(library: &Library) -> bool {
    library.editable && !library.removed
}

fn library(db: &dyn SqlBackend, id: i64) -> CoreResult<Library> {
    get_library(db, id)?.ok_or_else(|| CoreError::http(404, format!("no library {id}")))
}

/// The library the UI has open, and the collection when one is selected.
fn open_target(db: &dyn SqlBackend, state: &ConnectorState) -> CoreResult<SaveTarget> {
    let selection = state.get_selection();
    if selection.kind == SelectionKind::Collection
        && let Some(key) = selection.key.as_deref()
        && let Some(collection) = get_collection(db, key)?
    {
        let id = library_of_collection(db, key)?.unwrap_or(USER_LIBRARY);
        return Ok(SaveTarget { library: library(db, id)?, collection: Some(collection) });
    }
    let open = selection.library_id.map(|id| get_library(db, id)).transpose()?.flatten();
    Ok(SaveTarget { library: open.map_or_else(|| library(db, USER_LIBRARY), Ok)?, collection: None })
}

/// Where a save goes now: what the UI has open, or My Library when that library takes no items (or, with
/// `with_file`, no files).
pub fn save_target(db: &dyn SqlBackend, state: &ConnectorState, with_file: bool) -> CoreResult<SaveTarget> {
    let open = open_target(db, state)?;
    if takes_items(&open.library) && (open.library.files_editable || !with_file) {
        return Ok(open);
    }
    Ok(SaveTarget { library: library(db, USER_LIBRARY)?, collection: None })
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
        library_id: i64,
        collection_key: Option<String>,
    },
    Err(TargetError),
}

/// Parse a target ID (`"L<library>"`, `"C<collection key>"`) sent by the extension.
pub fn resolve_target(db: &dyn SqlBackend, id: Option<&str>) -> CoreResult<ResolvedTarget> {
    let id = id.unwrap_or_default();
    let (library_id, collection_key) = if let Some(key) = id.strip_prefix('C').filter(|key| !key.is_empty()) {
        let Some(library_id) = library_of_collection(db, key)? else {
            return Ok(ResolvedTarget::Err(TargetError::CollectionNotFound));
        };
        (library_id, Some(key.to_owned()))
    } else if let Some(library_id) = id.strip_prefix('L').and_then(|id| id.parse().ok()) {
        (library_id, None)
    } else {
        return Ok(ResolvedTarget::Err(TargetError::InvalidTarget));
    };
    let Some(library) = get_library(db, library_id)? else {
        return Ok(ResolvedTarget::Err(TargetError::InvalidTarget));
    };
    // A group that has become read-only since the list was shown: save to My Library rather than fail.
    Ok(if takes_items(&library) {
        ResolvedTarget::Ok { library_id, collection_key }
    } else {
        ResolvedTarget::Ok { library_id: USER_LIBRARY, collection_key: None }
    })
}

pub fn target_id_for(library_id: i64, collection_key: Option<&str>) -> String {
    match collection_key.filter(|s| !s.is_empty()) {
        Some(k) => format!("C{k}"),
        None => format!("L{library_id}"),
    }
}

/// Forget the selection when it is in a group. The popup of the Zinc Web extension lists only My Library, so its saves
/// must not end up in a group that others can read.
pub fn leave_group_selection(db: &dyn SqlBackend, state: &ConnectorState) {
    if !open_target(db, state).is_ok_and(|target| target.library.id == USER_LIBRARY) {
        state.set_selection_typed(UiSelection::default());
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

fn library_name(library: &Library) -> String {
    if library.id == USER_LIBRARY { LIBRARY_NAME.to_owned() } else { library.name.clone() }
}

/// A library and its collections, each below its parent.
fn library_targets(db: &dyn SqlBackend, library: &Library, recent: &HashSet<String>) -> CoreResult<Vec<TargetEntry>> {
    let entry = |id: String, name: String, level: usize| TargetEntry {
        recent: recent.contains(&id).then_some(true),
        id,
        name,
        files_editable: library.files_editable,
        level,
    };
    let all = list_collections(db, library.id)?;
    let all_keys: HashSet<&str> = all.iter().map(|c| c.key.as_str()).collect();
    let mut children: HashMap<Option<&str>, Vec<&Collection>> = HashMap::new();
    for c in &all {
        let p = c.parent_key.as_deref().filter(|pk| all_keys.contains(pk));
        children.entry(p).or_default().push(c);
    }

    let mut targets = vec![entry(target_id_for(library.id, None), library_name(library), 0)];
    let mut seen = HashSet::new();
    let below = |parent: Option<&str>, level: usize| {
        children.get(&parent).into_iter().flatten().rev().map(|c| (*c, level)).collect::<Vec<_>>()
    };
    let mut open = below(None, 1);
    while let Some((collection, level)) = open.pop() {
        if seen.insert(collection.key.as_str()) {
            targets.push(entry(target_id_for(library.id, Some(&collection.key)), collection.name.clone(), level));
            open.extend(below(Some(&collection.key), level + 1));
        }
    }
    Ok(targets)
}

/// The body of `/connector/getSelectedCollection`: where a save goes now, and the collections and tags of every
/// library that takes items.
pub fn selected_collection_response(
    db: &dyn SqlBackend,
    state: &ConnectorState,
) -> CoreResult<SelectedCollectionResponse> {
    let open = open_target(db, state)?;
    let target = save_target(db, state, false)?;
    let notice = (target.library.id != open.library.id)
        .then(|| format!("You cannot edit \"{}\": items are saved to {LIBRARY_NAME}.", open.library.name));

    let recent = state.recent_target_ids();
    let mut targets = Vec::new();
    let mut tags = BTreeMap::new();
    for library in list_libraries(db, false)?.iter().filter(|library| takes_items(library)) {
        targets.extend(library_targets(db, library, &recent)?);
        let used = list_tags(db, library.id)?.into_iter().map(|t| TagEntry { tag: t.tag }).collect();
        tags.insert(target_id_for(library.id, None), used);
    }

    let library_name = library_name(&target.library);
    Ok(SelectedCollectionResponse {
        notice,
        library_id: target.library.id,
        library_editable: true,
        files_editable: target.library.files_editable,
        editable: true,
        id: target.collection.as_ref().map(|_| target.id()),
        name: target.collection.as_ref().map_or_else(|| library_name.clone(), |c| c.name.clone()),
        library_name,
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
                library_id: 1,
                collection_key: None,
            }
        );
        assert_eq!(
            resolve_target(&db, Some("CCOLLAAA1")).unwrap(),
            ResolvedTarget::Ok {
                library_id: 1,
                collection_key: Some("COLLAAA1".into()),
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
                library_id: 1,
                collection_key: None,
            }
        );
    }
}
