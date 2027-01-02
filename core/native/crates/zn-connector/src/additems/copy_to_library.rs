//! Copies a top-level item with its files, links and annotations into another library.
//!
//! Follows Zotero's drag and drop between libraries (`collectionTree.jsx`, `_copyItem`): the copy gets keys of its
//! own, `owl:sameAs` links it and its files and notes to the originals, and copying the item again finds that copy.
//! The link of an item is written before its content, so a copy that stopped half-way is found too, and merging
//! completes it. `docs/spikes/verus-zn-sync/copies.rs` proves what follows from this order.
//! Notes and agent files come along only when [`CopyOptions`] asks for them.

use std::cell::RefCell;
use std::collections::HashMap;

use serde_json::{json, Map, Value};

use crate::additems::api::{add_file_with, AddFileEnv, AddFileRequest};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{FsBackend, SqlBackend, SqlRow, SqlValue};
use zn_db::db::annotations::{embedded_annotation_key, get_annotations, upsert_annotations};
use zn_db::db::attachments::is_agent_file;
use zn_db::db::collections::add_items_to_collection;
use zn_db::db::items::{create_item, patch_item_at, patch_item_in_tx, CreateItemOptions, ItemDetail};
use zn_db::db::keys::{generate_key, in_tx};
use zn_db::db::libraries::{
    assert_writable, get_library, item_uri, library_of_collection, library_uri_bases, USER_LIBRARY,
};
use zn_db::db::view_state::{get_hidden_annotations, set_hidden_annotations};
use zn_db::files::storage::{copy_verified_with, path_basename, path_dirname, resolve_stored_path_with_base};
use zn_ops::maintenance::{erase_items_with_fs, EraseStorageConfig};
use zn_search::search::fts::index_item;

pub mod existing;
mod rules;
use existing::Update;

const SAME_AS: &str = "owl:sameAs";

/// Where a copy goes: a library, or one of its collections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyTarget {
    pub library_id: i64,
    pub collection: Option<String>,
}

/// What comes along besides files, links, annotations and tags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopyOptions {
    pub notes: bool,
    pub agent_files: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyReport {
    /// The items in the target library, new copies and those that were there already.
    pub keys: Vec<String>,
    /// How many copies are new.
    pub copied: usize,
    /// The originals of the copies that were there already.
    pub existing: Vec<String>,
    /// How many of those copies were changed.
    pub updated: usize,
    /// New attachments with a file, whose text can be indexed.
    pub files: Vec<String>,
    pub notes_left_out: usize,
    pub agent_files_left_out: usize,
    /// Files left out because the group does not allow them.
    pub files_not_allowed: usize,
    /// Files left out because they are not on this computer.
    pub files_missing: usize,
    /// Files and notes that were chosen without the item they belong to.
    pub parts_left_out: usize,
    /// Why items could not be copied, one message each. The others were copied.
    pub problems: Vec<String>,
}

struct Source {
    key: String,
    library_id: i64,
    item_type: String,
    date_modified: String,
    data: Map<String, Value>,
    link_mode: String,
    content_type: Option<String>,
    path: Option<String>,
}

impl Source {
    fn from_row(row: &SqlRow) -> CoreResult<Self> {
        let text = |name: &str| row.get_str(name).unwrap_or_default().to_owned();
        Ok(Self {
            key: text("key"),
            library_id: row.get_i64("library_id").unwrap_or(USER_LIBRARY),
            item_type: text("item_type"),
            date_modified: text("date_modified"),
            data: serde_json::from_str(row.get_str("data").unwrap_or("{}"))?,
            link_mode: text("link_mode"),
            content_type: row.get_str("content_type").map(str::to_owned),
            path: row.get_str("path").filter(|path| !path.is_empty()).map(str::to_owned),
        })
    }

    fn is_agent_file(&self) -> bool {
        let name = self.data.get("filename").and_then(Value::as_str).or(self.path.as_deref());
        self.item_type == "attachment" && name.is_some_and(|name| is_agent_file(path_basename(name)))
    }

    fn is_snapshot(&self) -> bool {
        let content_type = self.content_type.as_deref().unwrap_or_default();
        self.link_mode == "imported_url"
            && (content_type.starts_with("text/html") || content_type.starts_with("application/xhtml"))
    }

    /// The fields that mean the same in every library.
    fn fields(&self) -> Map<String, Value> {
        let own = [
            "key", "version", "dateAdded", "dateModified", "deleted", "parentItem", "collections", "relations",
            "inPublications", "linkMode", "filename", "path", "md5", "mtime",
        ];
        self.data.iter().filter(|(k, _)| !own.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

fn sources(db: &dyn SqlBackend, condition: &str, key: &str) -> CoreResult<Vec<Source>> {
    db.query_rows(
        &format!(
            "SELECT i.key, i.library_id, i.item_type, i.date_modified, i.data, a.link_mode, a.content_type, a.path
             FROM items i LEFT JOIN attachments a ON a.item_key = i.key
             WHERE i.deleted = 0 AND {condition} ORDER BY i.date_added, i.rowid"
        ),
        &[SqlValue::Text(key.to_owned())],
    )?
    .iter()
    .map(Source::from_row)
    .collect()
}

/// Which choices these items need: whether there are notes among them or on them, and agent files.
pub fn options_for(db: &dyn SqlBackend, keys: &[String]) -> CoreResult<CopyOptions> {
    let mut found = CopyOptions::default();
    for key in keys {
        for item in sources(db, "(i.key = ?1 OR i.parent_key = ?1)", key)? {
            found.notes |= item.item_type == "note";
            found.agent_files |= item.is_agent_file();
        }
        if found.notes && found.agent_files {
            break;
        }
    }
    Ok(found)
}

/// The URIs under `owl:sameAs`, which may be one text or a list.
fn same_as(data: &Map<String, Value>) -> Vec<&str> {
    match data.get("relations").and_then(|relations| relations.get(SAME_AS)) {
        Some(Value::String(uri)) => vec![uri],
        Some(Value::Array(uris)) => uris.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

/// Changes the links that an item holds.
fn edit_links(db: &dyn SqlBackend, holder: &str, edit: impl FnOnce(&mut Vec<String>)) -> CoreResult<()> {
    let Some(holder) = sources(db, "i.key = ?", holder)?.into_iter().next() else {
        return Err(CoreError::http(404, "item not found"));
    };
    let mut uris: Vec<String> = same_as(&holder.data).into_iter().map(str::to_owned).collect();
    edit(&mut uris);
    let mut relations = holder.data.get("relations").and_then(Value::as_object).cloned().unwrap_or_default();
    if uris.is_empty() {
        relations.remove(SAME_AS);
    } else {
        relations.insert(SAME_AS.into(), Value::from(uris));
    }
    let patch = Map::from_iter([("relations".to_owned(), Value::Object(relations))]);
    // The link is not a change of the paper, so its date stays.
    patch_item_at(db, &holder.key, &patch, Some(&holder.date_modified))?;
    Ok(())
}

/// An item that this run has made, or is about to make.
struct Made {
    original: String,
    copy: String,
}

struct Copier<'a> {
    db: &'a dyn SqlBackend,
    fs: &'a dyn FsBackend,
    library_id: i64,
    files_allowed: bool,
    options: CopyOptions,
    env: AddFileEnv,
    report: CopyReport,
    made: Vec<Made>,
    /// The items of the library that hold a link, by the address of the other item. Read once, when it is needed.
    links: RefCell<Option<HashMap<String, Vec<String>>>>,
}

impl<'a> Copier<'a> {
    fn new(
        db: &'a dyn SqlBackend,
        fs: &'a dyn FsBackend,
        library_id: i64,
        options: CopyOptions,
        env: &AddFileEnv,
    ) -> CoreResult<Self> {
        let files_allowed =
            library_id == USER_LIBRARY || get_library(db, library_id)?.is_some_and(|library| library.files_editable);
        let (env, report, links) = (env.clone(), CopyReport::default(), RefCell::default());
        Ok(Self { db, fs, library_id, files_allowed, options, env, report, made: Vec::new(), links })
    }

    /// The items in this library that are linked to `source`, from either side. Items in the trash do not count.
    fn linked_copies(&self, source: &Source) -> CoreResult<Vec<String>> {
        let mut keys = Vec::new();
        for base in library_uri_bases(self.db, self.library_id)? {
            let prefix = format!("{base}/items/");
            keys.extend(same_as(&source.data).into_iter().filter_map(|uri| uri.strip_prefix(&prefix)).map(str::to_owned));
        }
        let mut links = self.links.borrow_mut();
        if links.is_none() {
            let mut found: HashMap<String, Vec<String>> = HashMap::new();
            let condition = format!("i.library_id = {} AND i.data LIKE '%\"' || ? || '\"%'", self.library_id);
            for item in sources(self.db, &condition, SAME_AS)? {
                for uri in same_as(&item.data) {
                    found.entry(uri.to_owned()).or_default().push(item.key.clone());
                }
            }
            *links = Some(found);
        }
        for base in library_uri_bases(self.db, source.library_id)? {
            let uri = format!("{base}/items/{}", source.key);
            keys.extend(links.iter().filter_map(|links| links.get(&uri)).flatten().cloned());
        }
        let mut copies = Vec::new();
        for key in keys {
            let there = sources(self.db, "i.key = ?", &key)?.iter().any(|item| item.library_id == self.library_id);
            if there && !copies.contains(&key) {
                copies.push(key);
            }
        }
        Ok(copies)
    }

    fn copy_into(&mut self, key: &str, collection: Option<&str>, update: Option<&Update>) -> CoreResult<()> {
        let Some(source) = sources(self.db, "i.parent_key IS NULL AND i.key = ?", key)?.into_iter().next() else {
            return Err(CoreError::http(404, "item not found"));
        };
        if source.library_id == self.library_id {
            return Err(CoreError::http(400, "the item is in this library already"));
        }
        let (existing, updated) = (self.report.existing.len(), self.report.updated);
        if let Some(copy) = self.copy_top_level(&source, update)? {
            let existed = self.report.existing.len() > existing;
            // A copy that was there is filed only with the answer, so that "Cancel" changes nothing.
            if let Some(collection) = collection
                && (!existed || update.is_some())
                && !existing::collections_of(self.db, &copy)?.iter().any(|key| key == collection)
            {
                add_items_to_collection(self.db, collection, std::slice::from_ref(&copy))?;
                if existed && self.report.updated == updated {
                    self.report.updated += 1;
                }
            }
            self.report.keys.push(copy);
        }
        Ok(())
    }

    fn copy_top_level(&mut self, source: &Source, update: Option<&Update>) -> CoreResult<Option<String>> {
        let copies = self.linked_copies(source)?;
        if let Some(key) = copies.first() {
            self.report.existing.push(source.key.clone());
            if let Some(update) = update {
                self.update_existing(source, &copies, update)?;
            }
            return Ok(Some(key.clone()));
        }
        let copy = self.all_or_nothing(|copier| {
            let copy = copier.copy_one(source, None)?;
            if let Some(copy) = &copy {
                for child in sources(copier.db, "i.parent_key = ?", &source.key)? {
                    copier.copy_one(&child, Some(copy))?;
                }
            }
            Ok(copy)
        })?;
        self.report.copied += usize::from(copy.is_some());
        Ok(copy)
    }

    /// When `run` fails, what it has made is erased again, with the links to it.
    fn all_or_nothing<T>(&mut self, run: impl FnOnce(&mut Self) -> CoreResult<T>) -> CoreResult<T> {
        let start = self.made.len();
        let error = match run(self) {
            Ok(done) => return Ok(done),
            Err(error) => error,
        };
        for Made { original, copy } in self.made.split_off(start).into_iter().rev() {
            self.erase(&copy)?;
            self.report.files.retain(|file| *file != copy);
            let uri = item_uri(self.db, self.library_id, &copy)?;
            let held = sources(self.db, "i.key = ?", &original)?;
            if held.first().is_some_and(|original| same_as(&original.data).contains(&uri.as_str())) {
                edit_links(self.db, &original, |uris| uris.retain(|held| *held != uri))?;
            }
        }
        Err(error)
    }

    /// Notes that the copy is about to be made, and links it. As in Zotero, the item in My Library holds the link.
    /// Otherwise the copy does, and this returns the address for it.
    fn link(&mut self, source: &Source, copy: &str) -> CoreResult<Option<String>> {
        self.made.push(Made { original: source.key.clone(), copy: copy.to_owned() });
        if source.library_id == USER_LIBRARY {
            let uri = item_uri(self.db, self.library_id, copy)?;
            edit_links(self.db, &source.key, |uris| uris.push(uri))?;
            return Ok(None);
        }
        let uri = item_uri(self.db, source.library_id, &source.key)?;
        if let Some(links) = self.links.borrow_mut().as_mut() {
            links.entry(uri.clone()).or_default().push(copy.to_owned());
        }
        Ok(Some(uri))
    }

    fn wants(&self, source: &Source) -> bool {
        (source.item_type != "note" || self.options.notes) && (!source.is_agent_file() || self.options.agent_files)
    }

    /// Copies one item without its children. `None` when it is left out, which the report counts. Only inside of
    /// [`Self::all_or_nothing`].
    fn copy_one(&mut self, source: &Source, parent: Option<&str>) -> CoreResult<Option<String>> {
        if source.item_type == "note" && !self.options.notes {
            self.report.notes_left_out += 1;
            return Ok(None);
        }
        if source.is_agent_file() && !self.options.agent_files {
            self.report.agent_files_left_out += 1;
            return Ok(None);
        }
        if source.item_type == "attachment" && source.link_mode != "linked_url" {
            return self.copy_file(source, parent);
        }
        let mut data = source.fields();
        if source.item_type == "attachment" {
            data.insert("linkMode".into(), Value::from("linked_url"));
        }
        if let Some(parent) = parent {
            data.insert("parentItem".into(), Value::from(parent));
        }
        let copy = generate_key();
        if let Some(uri) = self.link(source, &copy)? {
            data.insert("relations".into(), json!({ SAME_AS: [uri] }));
        }
        let options = CreateItemOptions { key: Some(copy.clone()), ..CreateItemOptions::default() };
        create_item(self.db, &data, Some(self.library_id), options)?;
        index_item(self.db, &copy)?;
        Ok(Some(copy))
    }

    fn copy_file(&mut self, source: &Source, parent: Option<&str>) -> CoreResult<Option<String>> {
        if !self.files_allowed {
            self.report.files_not_allowed += 1;
            return Ok(None);
        }
        let path = resolve_stored_path_with_base(source.path.as_deref(), self.env.base_dir.as_deref());
        let Some(path) = path.filter(|path| self.fs.exists(path)) else {
            self.report.files_missing += 1;
            return Ok(None);
        };
        // Groups have no linked files, and snapshots and agent files always stay in Zinc's own storage.
        let mut env = self.env.clone();
        if (self.library_id != USER_LIBRARY || source.is_snapshot() || source.is_agent_file())
            && let Some(view) = env.storage_view.as_mut()
        {
            view.dir = None;
        }
        let copy = generate_key();
        let link = self.link(source, &copy)?;
        let request = AddFileRequest {
            key: Some(copy.clone()),
            path: Some(path.clone()),
            content_type: source.content_type.clone(),
            parent_key: parent.map(str::to_owned),
            library_id: Some(self.library_id),
            keep_name: Some(true),
            ..AddFileRequest::default()
        };
        let added = add_file_with(self.db, self.fs, &request, None, &env)?;
        if let Some(uri) = link {
            edit_links(self.db, &copy, |uris| uris.push(uri))?;
        }
        self.complete_file(source, &path, &added, &copy)?;
        self.report.files.push(copy.clone());
        Ok(Some(copy))
    }

    /// Adds what a copied file has besides its content: fields, tags, annotations, and the pictures of a snapshot.
    fn complete_file(
        &self,
        source: &Source,
        path: &str,
        added: &ItemDetail,
        copy: &str,
    ) -> CoreResult<()> {
        let mut patch = source.fields();
        // The storage settings may have given the new file a tag.
        let mut tags = source.data.get("tags").and_then(Value::as_array).cloned().unwrap_or_default();
        tags.extend(added.data.get("tags").and_then(Value::as_array).cloned().unwrap_or_default());
        patch.insert("tags".into(), Value::Array(tags));
        let in_storage = added.data.get("linkMode").and_then(Value::as_str) == Some("imported_file");
        if source.link_mode == "imported_url" && in_storage {
            patch.insert("linkMode".into(), Value::from("imported_url"));
        }
        patch_item_at(self.db, copy, &patch, None)?;

        self.copy_annotations(get_annotations(self.db, &source.key)?, copy)?;
        // Those that the user removed in Zinc, but that are still in the file.
        let hidden = get_hidden_annotations(self.db, &source.key)?;
        if !hidden.is_empty() {
            set_hidden_annotations(self.db, copy, &hidden)?;
        }

        self.copy_pictures(source, path, copy)?;
        Ok(())
    }

    /// Copies the pictures of a snapshot that are not there yet. Returns whether there were any.
    fn copy_pictures(&self, source: &Source, path: &str, copy: &str) -> CoreResult<bool> {
        let folder = path_dirname(path);
        if !source.is_snapshot() || path_basename(&folder) != source.key {
            return Ok(false);
        }
        let rows = self
            .db
            .query_rows("SELECT path FROM attachments WHERE item_key = ?", &[SqlValue::Text(copy.to_owned())])?;
        let target = path_dirname(rows.first().and_then(|row| row.get_str("path")).unwrap_or_default());
        // The folder of the key holds nothing but this snapshot.
        if path_basename(&target) != copy {
            return Ok(false);
        }
        let mut any = false;
        for name in self.fs.read_dir(&folder)? {
            let (from, to) = (format!("{folder}/{name}"), format!("{target}/{name}"));
            let is_picture = name != path_basename(path) && !name.starts_with('.') && self.fs.read_dir(&from).is_err();
            if is_picture && !self.fs.exists(&to) {
                copy_verified_with(self.fs, &from, &to)?;
                any = true;
            }
        }
        Ok(any)
    }

    /// The key that an annotation gets in the copy. For one that is also in the PDF file, the reader looks for this key.
    fn annotation_key(&self, annotation: &Value, copy: &str) -> CoreResult<String> {
        embedded_annotation_key(self.db, copy, annotation["id"].as_str().unwrap_or_default(), false)
    }

    fn copy_annotations(&self, mut annotations: Vec<Value>, copy: &str) -> CoreResult<()> {
        for annotation in &mut annotations {
            let key = self.annotation_key(annotation, copy)?;
            if let Some(annotation) = annotation.as_object_mut() {
                annotation.remove("version");
                annotation.remove("key");
                annotation.insert("id".into(), Value::String(key));
            }
        }
        upsert_annotations(self.db, copy, &annotations)
    }

    /// Erases what Zinc has just made, with its files: also one in a folder that the user chose, and the pictures of a
    /// snapshot.
    fn erase(&self, key: &str) -> CoreResult<()> {
        for item in sources(self.db, "(i.key = ?1 OR i.parent_key = ?1)", key)? {
            let folder = path_dirname(item.path.as_deref().unwrap_or_default());
            // Only a snapshot has more files than its own. The folder of a linked file belongs to another program.
            if item.link_mode == "imported_url" && path_basename(&folder) == item.key {
                for name in self.fs.read_dir(&folder).unwrap_or_default() {
                    self.fs.remove_file(&format!("{folder}/{name}"))?;
                }
            }
        }
        let linked = self.env.storage_view.as_ref().map(|view| EraseStorageConfig {
            dir: view.dir.clone(),
            delete_files: true,
            prune_empty_dirs: view.prune_empty_dirs,
            base_dir: self.env.base_dir.clone(),
        });
        let storage = self.env.own_storage_dir.as_deref();
        erase_items_with_fs(self.db, Some(self.fs), &[key.to_owned()], storage, linked.as_ref())?;
        Ok(())
    }
}

/// Copies top-level items into another library. The originals stay where they are. A copy that exists already changes
/// only with an [`Update`].
pub fn copy_items_with_fs(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    keys: &[String],
    target: &CopyTarget,
    options: CopyOptions,
    update: Option<&Update>,
    env: &AddFileEnv,
) -> CoreResult<CopyReport> {
    assert_writable(db, target.library_id)?;
    if let Some(collection) = target.collection.as_deref()
        && library_of_collection(db, collection)? != Some(target.library_id)
    {
        return Err(CoreError::http(404, "collection not found"));
    }
    let mut copier = Copier::new(db, fs, target.library_id, options, env)?;
    for key in keys {
        let parent = db.query_rows(
            "SELECT parent_key FROM items WHERE key = ? AND parent_key IS NOT NULL",
            &[SqlValue::Text(key.clone())],
        )?;
        if let Some(parent) = parent.first().and_then(|row| row.get_str("parent_key")) {
            // It comes along with its item, when that is chosen too.
            copier.report.parts_left_out += usize::from(!keys.iter().any(|key| key == parent));
            continue;
        }
        if let Err(error) = copier.copy_into(key, target.collection.as_deref(), update) {
            copier.report.problems.push(match error {
                CoreError::Http { message, .. } => message,
                error => error.to_string(),
            });
        }
    }
    Ok(copier.report)
}

/// Moves a top-level item with its notes and files into another library, as Zotero does when the user picks another
/// library after a save: the original is erased, and nothing links to it. Returns the old and the new key of the item
/// and of each child. Files that the library does not take are erased too. After an error, the original is still there.
pub fn move_item_with_fs(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    key: &str,
    library_id: i64,
    env: &AddFileEnv,
) -> CoreResult<Vec<(String, String)>> {
    assert_writable(db, library_id)?;
    let Some(source) = sources(db, "i.parent_key IS NULL AND i.key = ?", key)?.into_iter().next() else {
        return Err(CoreError::http(404, "item not found"));
    };
    assert_writable(db, source.library_id)?;
    let everything = CopyOptions { notes: true, agent_files: true };
    let mut copier = Copier::new(db, fs, library_id, everything, env)?;
    copier.all_or_nothing(|copier| {
        let Some(copy) = copier.copy_one(&source, None)? else {
            return Err(CoreError::http(403, "the library does not take this file"));
        };
        for child in sources(db, "i.parent_key = ?", key)? {
            copier.copy_one(&child, Some(&copy))?;
        }
        if copier.report.files_missing > 0 {
            return Err(CoreError::http(409, "a file of the item is not on this computer"));
        }
        // Copying links the two. A link that the original holds is erased with it.
        if source.library_id != USER_LIBRARY {
            for made in &copier.made {
                edit_links(db, &made.copy, Vec::clear)?;
            }
        }
        copier.erase(key)
    })?;
    Ok(copier.made.into_iter().map(|made| (made.original, made.copy)).collect())
}

#[cfg(test)]
#[path = "copy_to_library/tests.rs"]
mod tests;
