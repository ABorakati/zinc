//! What happens to a copy that exists already: it is compared with its original, then merged or overwritten.
//!
//! The `owl:sameAs` links say which file or note of the copy belongs to which one of the original. Zinc does not
//! know which side was changed, so the user decides where the two differ.

use super::*;
use zn_base::schema::{canonical_field, has_field};

/// What to do with copies that exist already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// The copy becomes like the original. Files and notes that it has besides go to the trash.
    Overwrite,
    /// Adds what the copy does not have. The choices say what happens where the two differ.
    Merge(Vec<Choice>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// `Difference::item` and `Difference::part`.
    pub item: String,
    pub part: String,
    pub keep: Keep,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Keep {
    #[default]
    Existing,
    New,
    /// Both files or notes. A field has room for one value only.
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    Field,
    Note,
    File,
}

/// A field, note or file that is not the same in the original and in its copy.
#[derive(Debug, Clone, PartialEq)]
pub struct Difference {
    /// The original's key.
    pub item: String,
    /// The name of the field, or the key of the original note or file.
    pub part: String,
    pub kind: PartKind,
    pub existing: Side,
    pub new: Side,
}

/// The value of a field, the text of a note, or the name of a file.
#[derive(Debug, Clone, PartialEq)]
pub struct Side {
    /// The paper, note or file that this side belongs to.
    pub key: String,
    pub value: Value,
    pub date_modified: String,
    /// The file on disk. Another program may have changed it later than the item.
    pub file: Option<String>,
}

impl Side {
    fn new(source: &Source, field: &str, file: Option<String>) -> Self {
        Self {
            key: source.key.clone(),
            file,
            value: source.data.get(field).cloned().unwrap_or_default(),
            date_modified: source.date_modified.clone(),
        }
    }
}

/// How a file or note of the original relates to those of the copy.
enum Match {
    Same(String),
    Differs(String),
    Missing,
}

fn is_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => text.is_empty(),
        Some(Value::Array(list)) => list.is_empty(),
        _ => false,
    }
}

fn is_piece(source: &Source) -> bool {
    matches!(source.item_type.as_str(), "note" | "attachment")
}

/// The tags of the copy and those that only the original has.
fn all_tags(source: &Source, copy: &Source) -> Option<Value> {
    let tags = |item: &Source| item.data.get("tags").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut all = tags(copy);
    let known: Vec<Value> = all.iter().filter_map(|tag| tag.get("tag").cloned()).collect();
    let new: Vec<Value> =
        tags(source).into_iter().filter(|tag| tag.get("tag").is_some_and(|name| !known.contains(name))).collect();
    if new.is_empty() {
        return None;
    }
    all.extend(new);
    Some(Value::Array(all))
}

/// The fields with another value in the copy. An empty field is no difference: merging fills it.
fn differing_fields(source: &Source, copy: &Source) -> Vec<String> {
    let fields = source.fields();
    fields
        .iter()
        .filter(|(name, value)| {
            let there = copy.data.get(*name);
            name.as_str() != "tags" && !is_empty(Some(value)) && !is_empty(there) && there != Some(value)
        })
        .map(|(name, _)| name.clone())
        .collect()
}

impl Copier<'_> {
    fn file(&self, item: &Source) -> Option<String> {
        resolve_stored_path_with_base(item.path.as_deref(), self.env.base_dir.as_deref())
            .filter(|path| self.fs.exists(path))
    }

    fn same_piece(&self, one: &Source, other: &Source) -> CoreResult<bool> {
        if one.item_type != other.item_type {
            return Ok(false);
        }
        if one.item_type == "note" {
            return Ok(one.data.get("note") == other.data.get("note"));
        }
        let is_link = |item: &Source| item.link_mode == "linked_url";
        if is_link(one) || is_link(other) {
            return Ok(is_link(one) && is_link(other) && one.data.get("url") == other.data.get("url"));
        }
        let (Some(one), Some(other)) = (self.file(one), self.file(other)) else {
            return Ok(false);
        };
        Ok(self.fs.file_size(&one)? == self.fs.file_size(&other)? && self.fs.read_bytes(&one)? == self.fs.read_bytes(&other)?)
    }

    fn find(&self, piece: &Source, there: &[Source]) -> CoreResult<Match> {
        for other in there {
            if self.same_piece(piece, other)? {
                return Ok(Match::Same(other.key.clone()));
            }
        }
        let linked = self.linked_copies(piece)?;
        // After "Keep both" there are two, and the later one is the closer relative.
        let other = there.iter().rev().find(|other| linked.contains(&other.key));
        Ok(other.map_or(Match::Missing, |other| Match::Differs(other.key.clone())))
    }

    /// The pieces to compare: of a paper its files and notes, of a file or note without a paper itself.
    fn pieces(&self, source: &Source, copies: &[String]) -> CoreResult<(Vec<Source>, Vec<Source>)> {
        if !is_piece(source) {
            let children = |key: &str| sources(self.db, "i.parent_key = ?", key);
            return Ok((children(&source.key)?, children(&copies[0])?));
        }
        let mut there = Vec::new();
        for key in copies {
            there.extend(sources(self.db, "i.key = ?", key)?);
        }
        Ok((sources(self.db, "i.key = ?", &source.key)?, there))
    }

    fn can_copy(&self, piece: &Source) -> bool {
        let is_file = piece.item_type == "attachment" && piece.link_mode != "linked_url";
        self.wants(piece) && (!is_file || self.files_allowed && self.file(piece).is_some())
    }

    fn differences(&self, key: &str) -> CoreResult<Vec<Difference>> {
        let Some(source) = sources(self.db, "i.parent_key IS NULL AND i.key = ?", key)?.into_iter().next() else {
            return Ok(Vec::new());
        };
        let copies = self.linked_copies(&source)?;
        let Some(copy) = copies.first() else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        if !is_piece(&source)
            && let Some(copy) = sources(self.db, "i.key = ?", copy)?.first()
        {
            found.extend(differing_fields(&source, copy).into_iter().map(|field| Difference {
                item: source.key.clone(),
                kind: PartKind::Field,
                existing: Side::new(copy, &field, None),
                new: Side::new(&source, &field, None),
                part: field,
            }));
        }
        let (pieces, there) = self.pieces(&source, &copies)?;
        for piece in pieces.iter().filter(|piece| self.can_copy(piece)) {
            let Match::Differs(other) = self.find(piece, &there)? else { continue };
            let Some(other) = there.iter().find(|item| item.key == other) else { continue };
            let (kind, field) = match (piece.item_type.as_str(), piece.link_mode.as_str()) {
                ("note", _) => (PartKind::Note, "note"),
                (_, "linked_url") => (PartKind::File, "url"),
                _ => (PartKind::File, "filename"),
            };
            found.push(Difference {
                item: source.key.clone(),
                part: piece.key.clone(),
                kind,
                existing: Side::new(other, field, self.file(other)),
                new: Side::new(piece, field, self.file(piece)),
            });
        }
        Ok(found)
    }

    /// Adds the annotations that only the original file has. One with another comment or color in the copy stays as it
    /// is there, except with [`Update::Overwrite`].
    fn add_annotations(&self, source: &Source, copy: &str, update: &Update) -> CoreResult<bool> {
        if source.item_type != "attachment" {
            return Ok(false);
        }
        let place = |annotation: &Value| ["type", "text", "position"].map(|field| annotation[field].clone());
        let content = |annotation: &Value| (place(annotation), ["comment", "color"].map(|field| annotation[field].clone()));
        let known = get_annotations(self.db, copy)?;
        let (mut new, mut changed) = (Vec::new(), Vec::new());
        for mut annotation in get_annotations(self.db, &source.key)? {
            if known.iter().any(|old| content(old) == content(&annotation)) {
                continue;
            }
            let key = self.annotation_key(&annotation, copy)?;
            let same = |old: &&Value| old["id"] == key.as_str() || place(old) == place(&annotation);
            match known.iter().find(same) {
                None => new.push(annotation),
                Some(old) if *update == Update::Overwrite => {
                    annotation["id"] = old["id"].clone();
                    if let Some(annotation) = annotation.as_object_mut() {
                        annotation.remove("version");
                        annotation.remove("key");
                    }
                    changed.push(annotation);
                }
                Some(_) => {}
            }
        }
        let any = !new.is_empty() || !changed.is_empty();
        self.copy_annotations(new, copy)?;
        upsert_annotations(self.db, copy, &changed)?;
        Ok(any)
    }

    /// Whether the patch changed anything.
    fn patch(&self, item: &Source, mut patch: Map<String, Value>) -> CoreResult<bool> {
        patch.retain(|field, value| item.data.get(field) != Some(value));
        if patch.is_empty() {
            return Ok(false);
        }
        patch_item_at(self.db, &item.key, &patch, None)?;
        index_item(self.db, &item.key)?;
        Ok(true)
    }

    fn update_fields(&self, source: &Source, copy: &str, update: &Update) -> CoreResult<bool> {
        let load = || sources(self.db, "i.key = ?", copy).map(|items| items.into_iter().next());
        let Some(there) = load()? else {
            return Ok(false);
        };
        let mut patch = source.fields();
        let Update::Merge(choices) = update else {
            let changed = self.patch(&there, patch)?;
            // Loaded again, because another item type has other fields.
            let Some(there) = load()?.filter(|_| !is_piece(source)) else {
                return Ok(changed);
            };
            let mut left = there.fields();
            left.retain(|field, value| !is_empty(Some(value)) && is_empty(source.data.get(field)));
            for value in left.values_mut() {
                *value = if value.is_array() { Value::Array(Vec::new()) } else { Value::from("") };
            }
            return Ok(self.patch(&there, left)? || changed);
        };
        let differing = differing_fields(source, &there);
        let chosen = |field: &str| {
            choices.iter().any(|c| c.item == source.key && c.part == field && c.keep == Keep::New)
        };
        patch.retain(|field, value| {
            !is_empty(Some(value)) && (!differing.contains(field) || chosen(field))
        });
        // The copy can have another item type, and keep it. It then takes only the fields that this type has.
        if !chosen("itemType") {
            patch.retain(|field, _| canonical_field(field).is_none() || has_field(&there.item_type, field));
        }
        patch.remove("tags");
        patch.extend(all_tags(source, &there).map(|tags| ("tags".to_owned(), tags)));
        self.patch(&there, patch)
    }

    pub(super) fn update_existing(&mut self, source: &Source, copies: &[String], update: &Update) -> CoreResult<()> {
        let changed = self.all_or_nothing(|copier| copier.update_pieces(source, copies, update))?;
        self.report.updated += usize::from(changed);
        Ok(())
    }

    fn update_pieces(
        &mut self,
        source: &Source,
        copies: &[String],
        update: &Update,
    ) -> CoreResult<bool> {
        let (pieces, there) = self.pieces(source, copies)?;
        let parent = (!is_piece(source)).then(|| copies[0].as_str());
        let files_left_out = self.report.files_missing + self.report.files_not_allowed;
        // Files and notes of the copy that stay, those that another one replaces, and the new ones.
        let (mut stay, mut replaced, mut added, mut same) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for piece in &pieces {
            let found = self.find(piece, &there)?;
            let old = match found {
                Match::Same(key) => {
                    stay.push(key.clone());
                    same.push((piece, key));
                    continue;
                }
                Match::Missing => None,
                Match::Differs(key) => Some(key),
            };
            let keep = match (update, &old) {
                (Update::Overwrite, _) | (_, None) => Keep::New,
                (Update::Merge(choices), Some(_)) => choices
                    .iter()
                    .find(|choice| choice.item == source.key && choice.part == piece.key)
                    .map(|choice| choice.keep)
                    .unwrap_or_default(),
            };
            if keep == Keep::Existing {
                continue;
            }
            let Some(new) = self.copy_one(piece, parent)? else { continue };
            added.push(new.clone());
            if let Some(old) = old.filter(|_| keep == Keep::New) {
                replaced.push((old, new));
            }
        }
        if *update == Update::Overwrite {
            let files_stay = self.report.files_missing + self.report.files_not_allowed > files_left_out;
            for old in &there {
                let is_file = old.item_type == "attachment" && old.link_mode != "linked_url";
                let known = stay.contains(&old.key) || replaced.iter().any(|(key, _)| *key == old.key);
                if !known && self.wants(old) && !(is_file && files_stay) {
                    replaced.push((old.key.clone(), String::new()));
                }
            }
        }

        let db = self.db;
        let mut changed = !added.is_empty() || !replaced.is_empty();
        for new in &added {
            if parent.is_none() {
                for collection in collections_of(db, &copies[0])? {
                    add_items_to_collection(db, &collection, std::slice::from_ref(new))?;
                }
            }
        }
        for (piece, key) in &same {
            changed |= self.add_annotations(piece, key, update)?;
            changed |= self.update_fields(piece, key, update)?;
            // What is left to do when Zinc stopped right after storing the file.
            let stored = there.iter().any(|item| item.key == *key && item.link_mode == "imported_file");
            if stored && piece.link_mode == "imported_url" {
                let mode = Map::from_iter([("linkMode".to_owned(), Value::from("imported_url"))]);
                patch_item_at(db, key, &mode, None)?;
                changed = true;
            }
            if let Some(path) = self.file(piece) {
                changed |= self.copy_pictures(piece, &path, key)?;
            }
        }
        if parent.is_some() {
            changed |= self.update_fields(source, &copies[0], update)?;
        }
        // The trash comes last and at once: when something fails, the copy has lost nothing, and the new files and
        // notes can be erased again.
        in_tx(db, || {
            for (old, new) in &replaced {
                // The first file is the main file, so the new one takes the place of the old one.
                db.execute(
                    "UPDATE items SET date_added = old.date_added, data = json_set(data, '$.dateAdded', old.date_added)
                     FROM (SELECT date_added FROM items WHERE key = ?1) AS old WHERE key = ?2",
                    &[SqlValue::Text(old.clone()), SqlValue::Text(new.clone())],
                )?;
                patch_item_in_tx(db, old, &Map::from_iter([("deleted".to_owned(), Value::from(1))]), None)?;
            }
            Ok(())
        })?;
        Ok(changed)
    }
}

pub(super) fn collections_of(db: &dyn SqlBackend, key: &str) -> CoreResult<Vec<String>> {
    let rows = db.query_rows(
        "SELECT collection_key FROM collection_items WHERE item_key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows.iter().filter_map(|row| row.get_str("collection_key").map(str::to_owned)).collect())
}

/// Where these items and their copies in `library_id` differ. [`CopyOptions`] leaves notes out as when copying.
pub fn find_differences(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    keys: &[String],
    library_id: i64,
    options: CopyOptions,
    env: &AddFileEnv,
) -> CoreResult<Vec<Difference>> {
    let copier = Copier::new(db, fs, library_id, options, env)?;
    let mut all = Vec::new();
    for key in keys {
        all.extend(copier.differences(key)?);
    }
    Ok(all)
}
