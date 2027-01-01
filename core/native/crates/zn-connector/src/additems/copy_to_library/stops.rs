//! Zinc stops, or a statement fails, at every point of a copy, a merge and an overwrite.
//!
//! Every third statement, or all of them with `ZN_COPY_ALL=1` (a minute).
//!
//! This ties the model in `docs/spikes/verus-zn-sync/copies.rs` to the code: the names in brackets are its theorems.

use super::existing::{Choice, Keep, Update};
use super::*;
use std::cell::Cell;
use zn_base::traits::SqlRow;

/// The library, in which statement number `left` from now on fails. With `stops`, all later ones fail too.
struct Faulty<'a> {
    db: &'a RusqliteBackend,
    left: Cell<Option<usize>>,
    stops: bool,
}

impl Faulty<'_> {
    fn step(&self) -> CoreResult<()> {
        match self.left.get() {
            Some(0) => {
                if !self.stops {
                    self.left.set(None);
                }
                Err(CoreError::Io("made up for the test".into()))
            }
            left => {
                self.left.set(left.map(|left| left - 1));
                Ok(())
            }
        }
    }
}

impl SqlBackend for Faulty<'_> {
    fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
        self.step()?;
        self.db.query_rows(sql, params)
    }
    fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
        self.step()?;
        self.db.execute(sql, params)
    }
    fn execute_batch(&self, sql: &str) -> CoreResult<()> {
        // A failed ROLLBACK would leave the connection of the test in a transaction.
        if sql == "ROLLBACK" {
            return self.db.execute_batch(sql);
        }
        self.step()?;
        self.db.execute_batch(sql)
    }
    fn last_insert_rowid(&self) -> CoreResult<i64> {
        self.db.last_insert_rowid()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Copy,
    Merge(Keep),
    Overwrite,
}

/// A paper with every kind of piece, and the library it goes to.
struct Case {
    rig: Rig,
    paper: String,
    target: CopyTarget,
}

fn mark(key: &str, comment: &str) -> Value {
    json!({ "id": key, "type": "highlight", "text": comment, "comment": comment, "color": "#ffd400",
            "position": { "pageIndex": 0, "rects": [[1, 2, 3, 4]] } })
}

fn text(item: &Source) -> String {
    match (item.item_type.as_str(), item.link_mode.as_str()) {
        ("note", _) => item.data["note"].as_str().unwrap().into(),
        (_, "linked_url") => item.data["url"].as_str().unwrap().into(),
        _ => std::fs::read_to_string(path(item)).unwrap(),
    }
}

impl Case {
    /// `from_group`: a paper of a group goes to My Library, where the copy holds the link. Otherwise the other way.
    fn new(action: Action, from_group: bool) -> Self {
        let rig = Rig::new();
        let group = rig.group(1, true, true);
        let paper = rig.paper();
        let pdf = rig.file(Some(&paper), "paper.pdf", "application/pdf", "imported_file");
        upsert_annotations(&rig.db, &pdf, &[mark("MARK2345", "first")]).unwrap();
        let page = rig.file(Some(&paper), "page.html", "text/html", "imported_url");
        std::fs::write(path(&rig.get(&page)).with_file_name("figure.png"), "png").unwrap();
        rig.item(json!({ "itemType": "note", "note": "<p>one</p>", "parentItem": paper }));
        rig.item(json!({ "itemType": "attachment", "linkMode": "linked_url", "url": "https://a.org/1", "parentItem": paper }));
        let mut case = Self { rig, paper, target: group };
        if from_group {
            let copy = case.run(&case.rig.db, None).keys.remove(0);
            // The links of this first copy would make the second one find the original.
            case.rig.patch(&case.paper, json!({ "relations": {} }));
            for child in case.rig.children(&case.paper) {
                case.rig.patch(&child.key, json!({ "relations": {} }));
            }
            case.rig.db.execute("UPDATE items SET deleted = 1 WHERE library_id = 1", &[]).unwrap();
            case.paper = copy;
            case.target = CopyTarget { library_id: USER_LIBRARY, collection: None };
        }
        if action != Action::Copy {
            let copy = case.run(&case.rig.db, None).keys.remove(0);
            let rig = &case.rig;
            for child in rig.children(&case.paper) {
                match child.link_mode.as_str() {
                    "imported_file" => {
                        std::fs::write(path(&child), "new pdf").unwrap();
                        upsert_annotations(&rig.db, &child.key, &[mark("MARK6789", "second")]).unwrap();
                    }
                    "" => rig.patch(&child.key, json!({ "note": "<p>new</p>" })),
                    _ => {}
                }
            }
            rig.patch(&case.paper, json!({ "title": "New title", "volume": "7" }));
            rig.patch(&copy, json!({ "pages": "1-2", "tags": [{ "tag": "theirs" }] }));
            rig.item(json!({ "itemType": "note", "note": "<p>theirs</p>", "parentItem": copy }));
            rig.item(json!({ "itemType": "note", "note": "<p>added</p>", "parentItem": case.paper }));
        }
        case
    }

    fn run(&self, db: &dyn SqlBackend, update: Option<&Update>) -> CopyReport {
        let keys = [self.paper.clone()];
        copy_items_with_fs(db, &NativeFs, &keys, &self.target, ALL, update, &self.rig.env).unwrap_or_default()
    }

    fn update(&self, action: Action) -> Option<Update> {
        match action {
            Action::Copy => None,
            Action::Overwrite => Some(Update::Overwrite),
            Action::Merge(keep) => {
                let choice = |part: &str| Choice { item: self.paper.clone(), part: part.into(), keep };
                let mut all = vec![choice("title")];
                all.extend(self.rig.children(&self.paper).iter().map(|child| choice(&child.key)));
                Some(Update::Merge(all))
            }
        }
    }

    /// What a paper is to a person: its fields, and its pieces with their tags, marks and pictures.
    fn view(&self, key: &str) -> Vec<String> {
        let rig = &self.rig;
        let describe = |item: &Source| {
            let mut fields = item.fields();
            fields.retain(|_, value| value.as_str() != Some(""));
            let mut marks: Vec<String> = Vec::new();
            let mut pictures = 0;
            if item.item_type == "attachment" {
                let all = get_annotations(&rig.db, &item.key).unwrap();
                marks = all.iter().map(|mark| mark["comment"].to_string()).collect();
                marks.sort();
                if item.link_mode == "imported_url" {
                    pictures = std::fs::read_dir(path(item).parent().unwrap()).unwrap().count() - 1;
                }
            }
            format!("{} {marks:?} {pictures} {}", item.link_mode, Value::Object(fields))
        };
        let mut all: Vec<String> =
            rig.children(key).iter().map(|item| format!("{} {}", text(item), describe(item))).collect();
        all.sort();
        all.insert(0, describe(&rig.get(key)));
        all
    }

    fn copies(&self) -> Vec<String> {
        let condition = format!("i.parent_key IS NULL AND i.key != ?1 AND i.library_id = {}", self.target.library_id);
        sources(&self.rig.db, &condition, &self.paper).unwrap().into_iter().map(|item| item.key).collect()
    }

    /// The texts of all pieces of the copy, also of those in the trash.
    fn kept(&self, trash: bool) -> Vec<String> {
        let rows = self.rig.db.query_rows(
            "SELECT i.key, i.library_id, i.item_type, i.date_modified, i.data, a.link_mode, a.content_type, a.path
             FROM items i LEFT JOIN attachments a ON a.item_key = i.key JOIN items p ON p.key = i.parent_key
             WHERE i.library_id = ? AND p.deleted = 0 AND i.deleted <= ?",
            &[SqlValue::Integer(self.target.library_id), SqlValue::Integer(i64::from(trash))],
        ).unwrap();
        rows.iter().map(|row| text(&Source::from_row(row).unwrap())).collect()
    }
}

fn sweep(action: Action, from_group: bool) {
    let whole = Case::new(action, from_group);
    let update = whole.update(action);
    whole.run(&whole.rig.db, update.as_ref());
    let done = whole.view(&whole.copies()[0]);

    let all = std::env::var_os("ZN_COPY_ALL").is_some();
    for stops in [true, false] {
        // The two sweeps look at different statements.
        let mut n = if all { 0 } else { usize::from(stops) };
        loop {
            let case = Case::new(action, from_group);
            let at = format!("{action:?}, from a group: {from_group}, statement {n}, stops: {stops}");
            let update = case.update(action);
            let (original, before) = (case.view(&case.paper), case.kept(false));
            let old_copy = case.copies().first().map(|copy| case.view(copy));
            let db = Faulty { db: &case.rig.db, left: Cell::new(Some(n)), stops };
            let report = case.run(&db, update.as_ref());
            let happened = if stops { db.left.get() == Some(0) } else { db.left.get().is_none() };

            // [the_original_never_changes]
            assert_eq!(case.view(&case.paper), original, "{at}");
            // [nothing_is_lost]
            let kept = case.kept(true);
            assert!(before.iter().all(|piece| kept.contains(piece)), "{at}: {before:?} {kept:?}");
            // [at_most_one_copy]
            assert!(case.copies().len() <= 1, "{at}: {:?}", case.copies());
            // [the_old_pieces_go_last]
            let left = case.kept(false);
            if before.iter().any(|piece| !left.contains(piece)) {
                let new: Vec<String> = case.rig.children(&case.paper).iter().map(text).collect();
                assert!(new.iter().all(|piece| left.contains(piece)), "{at}: {left:?}");
            }
            if !happened {
                assert!(report.problems.is_empty(), "{at}: {report:?}");
                assert!(n > 20, "{at}");
                break;
            }
            // [a_failed_copy_leaves_nothing]
            if !stops && action == Action::Copy && !report.problems.is_empty() {
                assert!(case.copies().is_empty(), "{at}: {report:?}");
            }

            // [trying_again_finishes]: the same action again, where a copy that is there is merged.
            let again = case.run(&case.rig.db, update.as_ref());
            assert!(again.problems.is_empty(), "{at}: {again:?}");
            if action == Action::Copy && !again.existing.is_empty() {
                case.run(&case.rig.db, Some(&Update::Merge(Vec::new())));
            }
            let copies = case.copies();
            assert_eq!(copies.len(), 1, "{at}: {copies:?}");
            let view = case.view(&copies[0]);
            // Limits, in the model too: a file made just before the stop keeps its file name as title, and the old
            // version of a piece stays beside the new one, because the next merge finds the new one there already.
            let plain = |piece: &String| piece.replace("\"My p", "\"p");
            let (view, done): (Vec<_>, Vec<_>) = (view.iter().map(plain).collect(), done.iter().map(plain).collect());
            let extra: Vec<_> = view.iter().filter(|piece| !done.contains(piece)).collect();
            assert!(done.iter().all(|piece| view.contains(piece)), "{at}: {view:#?} {done:#?}");
            let known: Vec<_> = old_copy.iter().flatten().map(plain).collect();
            let may_stay = stops && action == Action::Merge(Keep::New);
            assert!(extra.is_empty() || may_stay && extra.iter().all(|piece| known.contains(piece)), "{at}: {extra:#?}");
            assert_eq!(view.len(), done.len() + extra.len(), "{at}: {view:#?}");
            n += if all { 1 } else { 3 };
        }
    }
}

#[test]
fn a_copy_that_stops_anywhere_can_be_finished() {
    sweep(Action::Copy, false);
    sweep(Action::Copy, true);
}

#[test]
fn a_merge_that_stops_anywhere_can_be_finished() {
    for from_group in [false, true] {
        sweep(Action::Merge(Keep::New), from_group);
        sweep(Action::Merge(Keep::Existing), from_group);
    }
}

#[test]
fn an_overwrite_that_stops_anywhere_can_be_finished() {
    sweep(Action::Overwrite, false);
    sweep(Action::Overwrite, true);
}
