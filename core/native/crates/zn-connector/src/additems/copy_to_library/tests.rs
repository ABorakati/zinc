use super::*;
use serde_json::json;
use std::path::{Path, PathBuf};
use zn_db::db::collections::{create_collection, CreateCollectionOptions};
use zn_db::db::items::{get_item_detail, patch_item};
use zn_db::db::libraries::{upsert_group_library, GroupInfo};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::{generate_key, storage_view_with, FilesConfig, NativeFs};

const ALL: CopyOptions = CopyOptions { notes: true, agent_files: true };

struct Rig {
    db: RusqliteBackend,
    root: PathBuf,
    env: AddFileEnv,
}

impl Drop for Rig {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

impl Rig {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("zinc-copy-{}", generate_key()));
        let storage = root.join("storage");
        std::fs::create_dir_all(&storage).unwrap();
        let env = AddFileEnv {
            own_storage_dir: Some(storage.to_string_lossy().into_owned()),
            storage_view: Some(storage_view_with(&FilesConfig::default(), None, None)),
            ..AddFileEnv::default()
        };
        Self { db: RusqliteBackend::open_library(":memory:").unwrap(), root, env }
    }

    fn group(&self, group_id: i64, editable: bool, files_editable: bool) -> CopyTarget {
        let info = GroupInfo { group_id, name: format!("Group {group_id}"), editable, files_editable, version: 1 };
        CopyTarget { library_id: upsert_group_library(&self.db, &info).unwrap().id, collection: None }
    }

    fn item(&self, data: Value) -> String {
        let detail = create_item(&self.db, data.as_object().unwrap(), None, CreateItemOptions::default()).unwrap();
        key_of(&detail).unwrap()
    }

    fn paper(&self) -> String {
        self.item(json!({
            "itemType": "journalArticle", "title": "A paper", "DOI": "10.1000/1", "inPublications": true,
            "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }],
            "tags": [{ "tag": "qubits" }, { "tag": "auto", "type": 1 }],
        }))
    }

    /// A stored file, in the folder of its key as Zinc keeps it.
    fn file(&self, parent: Option<&str>, name: &str, content_type: &str, link_mode: &str) -> String {
        let source = self.root.join(name);
        std::fs::write(&source, name).unwrap();
        let request = AddFileRequest {
            path: Some(source.to_string_lossy().into_owned()),
            content_type: Some(content_type.to_owned()),
            parent_key: parent.map(str::to_owned),
            ..AddFileRequest::default()
        };
        let key = key_of(&add_file_with(&self.db, &NativeFs, &request, None, &self.env).unwrap()).unwrap();
        self.patch(&key, json!({ "linkMode": link_mode, "title": format!("My {name}") }));
        key
    }

    fn patch(&self, key: &str, patch: Value) {
        patch_item(&self.db, key, patch.as_object().unwrap()).unwrap();
    }

    fn copy(&self, key: &str, target: &CopyTarget, options: CopyOptions) -> CopyReport {
        copy_items_with_fs(&self.db, &NativeFs, &[key.to_owned()], target, options, &self.env).unwrap()
    }

    fn children(&self, key: &str) -> Vec<Source> {
        sources(&self.db, "i.parent_key = ?", key).unwrap()
    }

    fn get(&self, key: &str) -> Source {
        sources(&self.db, "i.key = ?", key).unwrap().remove(0)
    }

    fn count(&self) -> i64 {
        self.db.query_rows("SELECT count(*) AS n FROM items", &[]).unwrap()[0].get_i64("n").unwrap()
    }
}

fn path(item: &Source) -> &Path {
    Path::new(item.path.as_deref().unwrap())
}

#[test]
fn a_paper_goes_to_a_group_with_its_pdf_link_annotations_and_tags() {
    let rig = Rig::new();
    let paper = rig.paper();
    let pdf = rig.file(Some(&paper), "paper.pdf", "application/pdf", "imported_file");
    rig.patch(&pdf, json!({ "tags": [{ "tag": "scan" }] }));
    let mark = json!({ "id": "MARK2345", "key": "MARK2345", "version": 7, "type": "highlight", "text": "nice", "sortIndex": "1" });
    upsert_annotations(&rig.db, &pdf, &[mark]).unwrap();
    rig.item(json!({ "itemType": "attachment", "linkMode": "linked_url", "title": "Page", "url": "https://example.org", "parentItem": paper }));
    let mut group = rig.group(1, true, true);
    let collection = create_collection(
        &rig.db, "Reading", None, Some(group.library_id), CreateCollectionOptions::default(),
    ).unwrap().key;
    group.collection = Some(collection.clone());

    let report = rig.copy(&paper, &group, CopyOptions::default());
    let [copy] = report.keys.as_slice() else { panic!("{report:?}") };
    let detail = get_item_detail(&rig.db, copy).unwrap().unwrap();
    assert_ne!(*copy, paper);
    assert_eq!(rig.get(copy).library_id, group.library_id);
    assert_eq!((&detail.data["title"], &detail.data["DOI"]), (&json!("A paper"), &json!("10.1000/1")));
    assert_eq!(detail.data["creators"][0]["lastName"], "Lovelace");
    assert_eq!(detail.data["tags"], rig.get(&paper).data["tags"]);
    assert!(!detail.data.contains_key("inPublications"), "My Publications is part of My Library only");
    assert_eq!(detail.collections, [collection]);

    let children = rig.children(copy);
    assert_eq!(children.len(), 2);
    let file = children.iter().find(|child| child.link_mode == "imported_file").unwrap();
    assert_eq!(report.files, [file.key.as_str()]);
    assert_eq!((&file.data["title"], &file.data["tags"]), (&json!("My paper.pdf"), &json!([{ "tag": "scan" }])));
    let link = children.iter().find(|child| child.link_mode == "linked_url").unwrap();
    assert_eq!(link.data["url"], "https://example.org");
    let marks = get_annotations(&rig.db, &file.key).unwrap();
    assert_eq!((marks.len(), &marks[0]["text"]), (1, &json!("nice")));
    assert!(marks[0]["id"] != "MARK2345" && marks[0].get("version").is_none() && marks[0].get("key").is_none());

    // Two files: writing into one, as a PDF viewer does, leaves the other as it was.
    let original = rig.get(&pdf);
    assert_eq!(path(file).parent().unwrap(), rig.root.join("storage").join(&file.key));
    std::fs::write(path(&original), "annotated").unwrap();
    assert_eq!(std::fs::read_to_string(path(file)).unwrap(), "paper.pdf");
    assert_eq!(get_annotations(&rig.db, &pdf).unwrap()[0]["id"], "MARK2345");
}

#[test]
fn notes_and_agent_files_come_along_only_when_asked() {
    let rig = Rig::new();
    let paper = rig.paper();
    rig.item(json!({ "itemType": "note", "note": "<p>private</p>", "parentItem": paper }));
    rig.file(Some(&paper), "AGENTS.md", "text/markdown", "imported_file");
    rig.file(Some(&paper), "data.md", "text/markdown", "imported_file");
    let kinds = |report: &CopyReport| {
        let children = rig.children(&report.keys[0]);
        (children.iter().any(|c| c.item_type == "note"), children.iter().any(Source::is_agent_file), children.len())
    };

    let report = rig.copy(&paper, &rig.group(1, true, true), CopyOptions::default());
    assert_eq!(kinds(&report), (false, false, 1));
    assert_eq!((report.notes_left_out, report.agent_files_left_out), (1, 1));
    let report = rig.copy(&paper, &rig.group(2, true, true), CopyOptions { notes: true, agent_files: false });
    assert_eq!(kinds(&report), (true, false, 2));
    let report = rig.copy(&paper, &rig.group(3, true, true), CopyOptions { notes: false, agent_files: true });
    assert_eq!(kinds(&report), (false, true, 2));
    let report = rig.copy(&paper, &rig.group(4, true, true), ALL);
    assert_eq!((kinds(&report), report.notes_left_out, report.agent_files_left_out), ((true, true, 3), 0, 0));

    // A note on its own follows the same rule.
    let note = rig.item(json!({ "itemType": "note", "note": "<p>private</p>" }));
    let report = rig.copy(&note, &rig.group(1, true, true), CopyOptions::default());
    assert_eq!((report.keys.len(), report.notes_left_out), (0, 1));
    let report = rig.copy(&note, &rig.group(1, true, true), ALL);
    assert_eq!(rig.get(&report.keys[0]).data["note"], "<p>private</p>");
}

#[test]
fn copying_again_finds_the_copy_and_its_original() {
    let rig = Rig::new();
    let paper = rig.paper();
    rig.db.execute("UPDATE items SET date_modified = '2020-01-01T00:00:00Z' WHERE key = ?", &[SqlValue::Text(paper.clone())]).unwrap();
    let (group, other) = (rig.group(1, true, true), rig.group(2, true, true));
    let mine = CopyTarget { library_id: USER_LIBRARY, collection: None };
    let copy = rig.copy(&paper, &group, ALL).keys.remove(0);
    assert_eq!(rig.get(&paper).date_modified, "2020-01-01T00:00:00Z", "copying is not a change of the paper");
    assert_eq!(rig.get(&paper).data["relations"][SAME_AS], json!([format!("http://zotero.org/groups/1/items/{copy}")]));

    let items = rig.count();
    let again = rig.copy(&paper, &group, ALL);
    assert_eq!((again.keys, again.existing), (vec![copy.clone()], 1));
    assert_eq!(rig.copy(&copy, &mine, ALL).keys, [paper.as_str()]);
    assert_eq!(rig.count(), items);

    // Between two groups the copy holds the link, and the original finds it too.
    let third = rig.copy(&copy, &other, ALL).keys.remove(0);
    assert_eq!(rig.copy(&copy, &other, ALL).keys, [third.as_str()]);
    assert_eq!(rig.copy(&third, &group, ALL).keys, [copy.as_str()]);
    // A link to a group stays when another one is added, and a copy in the trash does not count.
    rig.patch(&copy, json!({ "deleted": 1 }));
    let fresh = rig.copy(&paper, &group, ALL);
    assert!(fresh.existing == 0 && fresh.keys[0] != copy);
    assert_eq!(same_as(&rig.get(&paper).data).len(), 2);
}

#[test]
fn files_links_and_notes_are_linked_to_their_originals_too() {
    let rig = Rig::new();
    let paper = rig.paper();
    rig.file(Some(&paper), "paper.pdf", "application/pdf", "imported_file");
    rig.item(json!({ "itemType": "note", "note": "<p>private</p>", "parentItem": paper }));
    rig.item(json!({ "itemType": "attachment", "linkMode": "linked_url", "title": "Page", "url": "https://example.org", "parentItem": paper }));
    let (group, other) = (rig.group(1, true, true), rig.group(2, true, true));
    let linked = |from: &str, to: &CopyTarget| {
        let mut copies: Vec<String> =
            rig.children(from).iter().map(|child| linked_copy(&rig.db, child, to.library_id).unwrap().unwrap()).collect();
        copies.sort();
        copies
    };
    let keys = |parent: &str| {
        let mut keys: Vec<String> = rig.children(parent).into_iter().map(|child| child.key).collect();
        keys.sort();
        keys
    };
    let copy = rig.copy(&paper, &group, ALL).keys.remove(0);
    assert_eq!((linked(&paper, &group), keys(&copy).len()), (keys(&copy), 3));
    let third = rig.copy(&copy, &other, ALL).keys.remove(0);
    assert_eq!(linked(&copy, &other), keys(&third));
    assert_eq!(linked(&third, &group), keys(&copy));
}

#[test]
fn a_group_without_files_gets_the_paper_only() {
    let rig = Rig::new();
    let paper = rig.paper();
    rig.file(Some(&paper), "paper.pdf", "application/pdf", "imported_file");
    rig.item(json!({ "itemType": "attachment", "linkMode": "linked_url", "title": "Page", "url": "https://example.org", "parentItem": paper }));
    let report = rig.copy(&paper, &rig.group(1, true, false), ALL);
    assert_eq!((report.files_not_allowed, report.files.len()), (1, 0));
    assert_eq!(rig.children(&report.keys[0]).iter().map(|c| c.link_mode.as_str()).collect::<Vec<_>>(), ["linked_url"]);
}

#[test]
fn linked_files_are_stored_and_missing_files_are_counted() {
    let rig = Rig::new();
    let paper = rig.paper();
    let linked = rig.file(Some(&paper), "paper.pdf", "application/pdf", "linked_file");
    let gone = rig.file(Some(&paper), "gone.pdf", "application/pdf", "imported_file");
    std::fs::remove_file(path(&rig.get(&gone))).unwrap();
    let report = rig.copy(&paper, &rig.group(1, true, true), ALL);
    let children = rig.children(&report.keys[0]);
    assert_eq!((children.len(), children[0].link_mode.as_str(), report.files_missing), (1, "imported_file", 1));
    assert_eq!(rig.get(&linked).link_mode, "linked_file");
}

#[test]
fn a_storage_folder_of_the_users_choice_is_for_my_library_only() {
    let mut rig = Rig::new();
    let view = rig.env.storage_view.as_mut().unwrap();
    view.dir = Some(rig.root.join("papers").to_string_lossy().into_owned());
    (view.auto, view.linked, view.allowed_ext) = (true, true, Vec::new());
    let own = |rig: &Rig, item: &Source| path(item).starts_with(rig.root.join("storage"));
    let paper = rig.paper();
    for (name, kind, mode) in [
        ("paper.pdf", "application/pdf", "imported_file"),
        ("page.html", "text/html", "imported_url"),
        ("AGENTS.md", "text/markdown", "imported_file"),
    ] {
        rig.file(Some(&paper), name, kind, mode);
    }
    let in_group = rig.copy(&paper, &rig.group(1, true, true), ALL).keys.remove(0);
    assert!(rig.children(&in_group).iter().all(|file| own(&rig, file) && file.link_mode != "linked_file"));

    rig.patch(&paper, json!({ "relations": {} }));
    let back = rig.copy(&in_group, &CopyTarget { library_id: USER_LIBRARY, collection: None }, ALL).keys.remove(0);
    for file in rig.children(&back) {
        assert_eq!(own(&rig, &file), path(&file).extension().unwrap() != "pdf", "{:?}", file.path);
    }
}

#[test]
fn a_snapshot_keeps_its_pictures() {
    let rig = Rig::new();
    let paper = rig.paper();
    let page = rig.file(Some(&paper), "page.html", "text/html", "imported_url");
    let folder = path(&rig.get(&page)).parent().unwrap().to_owned();
    std::fs::write(folder.join("figure.png"), "png").unwrap();
    std::fs::write(folder.join(".zotero-ft-cache"), "text").unwrap();
    std::fs::create_dir(folder.join("more")).unwrap();
    let report = rig.copy(&paper, &rig.group(1, true, true), ALL);
    let copy = rig.children(&report.keys[0]).remove(0);
    assert_eq!((copy.link_mode.as_str(), &copy.data["linkMode"]), ("imported_url", &json!("imported_url")));
    let mut names: Vec<String> = std::fs::read_dir(path(&copy).parent().unwrap()).unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["figure.png", "page.html"]);
}

#[test]
fn a_failed_copy_leaves_nothing_behind_and_the_others_are_copied() {
    let rig = Rig::new();
    let (bad, good) = (rig.paper(), rig.paper());
    rig.file(Some(&bad), "first.pdf", "application/pdf", "imported_file");
    let broken = rig.file(Some(&bad), "second.pdf", "application/pdf", "imported_file");
    // This mark is not JSON, so the second file fails after the first was copied.
    rig.db.execute(
        "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES('MARK2345', ?, 'broken', '')",
        &[SqlValue::Text(broken)],
    ).unwrap();
    let group = rig.group(1, true, true);
    let folders = || std::fs::read_dir(rig.root.join("storage")).unwrap().count();
    let before = (rig.count(), folders());
    let keys = [bad.clone(), good, "NOPE2345".to_owned()];
    let report = copy_items_with_fs(&rig.db, &NativeFs, &keys, &group, ALL, &rig.env).unwrap();
    assert_eq!((report.keys.len(), report.problems.len()), (1, 2), "{report:?}");
    assert_eq!((rig.count(), folders()), (before.0 + 1, before.1));
    assert!(same_as(&rig.get(&bad).data).is_empty());
}

#[test]
fn refused_targets_change_nothing() {
    let rig = Rig::new();
    let paper = rig.paper();
    let group = rig.group(1, true, true);
    let mine = create_collection(&rig.db, "Mine", None, None, CreateCollectionOptions::default()).unwrap().key;
    let items = rig.count();
    let run = |target: &CopyTarget| copy_items_with_fs(&rig.db, &NativeFs, std::slice::from_ref(&paper), target, ALL, &rig.env);
    assert!(run(&rig.group(2, false, false)).unwrap_err().to_string().contains("read-only"));
    assert!(run(&CopyTarget { collection: Some(mine), ..group }).is_err());
    let same = run(&CopyTarget { library_id: USER_LIBRARY, collection: None }).unwrap();
    assert_eq!(same.problems, ["the item is in this library already"]);
    assert_eq!(rig.count(), items);
}
