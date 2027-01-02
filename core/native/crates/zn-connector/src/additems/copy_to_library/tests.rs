use super::*;
use serde_json::json;
use std::path::{Path, PathBuf};
use zn_db::db::collections::{create_collection, CreateCollectionOptions};
use zn_db::db::items::{get_item_detail, patch_item};
use zn_db::db::libraries::{upsert_group_library, GroupInfo};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::{generate_key, storage_view_with, FilesConfig, NativeFs};

const ALL: CopyOptions = CopyOptions { notes: true, agent_files: true };

fn key_of(detail: &ItemDetail) -> CoreResult<String> {
    Ok(detail.data["key"].as_str().unwrap().to_owned())
}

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
        copy_items_with_fs(&self.db, &NativeFs, &[key.to_owned()], target, options, None, &self.env).unwrap()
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
fn an_existing_copy_is_filed_only_when_it_is_updated() {
    let rig = Rig::new();
    let paper = rig.paper();
    let mut group = rig.group(1, true, true);
    let copy = rig.copy(&paper, &group, CopyOptions::default()).keys.remove(0);
    let shelf = create_collection(&rig.db, "Shelf", None, Some(group.library_id), CreateCollectionOptions::default()).unwrap().key;
    group.collection = Some(shelf.clone());
    let filed = || get_item_detail(&rig.db, &copy).unwrap().unwrap().collections;

    assert_eq!(rig.copy(&paper, &group, CopyOptions::default()).existing, [paper.clone()]);
    assert!(filed().is_empty(), "the question is still open");

    let merge = super::existing::Update::Merge(Vec::new());
    let run = || {
        let keys = std::slice::from_ref(&paper);
        copy_items_with_fs(&rig.db, &NativeFs, keys, &group, CopyOptions::default(), Some(&merge), &rig.env).unwrap().updated
    };
    assert_eq!(run(), 1, "filing it is a change");
    assert_eq!(filed(), [shelf]);
    assert_eq!(run(), 0);
}

#[test]
fn a_paper_goes_to_a_group_with_its_pdf_link_annotations_and_tags() {
    let rig = Rig::new();
    let paper = rig.paper();
    let pdf = rig.file(Some(&paper), "paper.pdf", "application/pdf", "imported_file");
    rig.patch(&pdf, json!({ "tags": [{ "tag": "scan" }] }));
    std::fs::write(path(&rig.get(&pdf)).with_file_name("other.txt"), "not the attachment").unwrap();
    let mark = json!({ "id": "MARK2345", "key": "MARK2345", "version": 7, "type": "highlight", "text": "nice", "sortIndex": "1" });
    upsert_annotations(&rig.db, &pdf, &[mark]).unwrap();
    set_hidden_annotations(&rig.db, &pdf, &["GONE2345".to_owned()]).unwrap();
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
    assert!(!detail.data.contains_key("linkMode"));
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
    let in_file = embedded_annotation_key(&rig.db, &file.key, "MARK2345", false).unwrap();
    assert_eq!(marks[0]["id"], in_file.as_str(), "the reader finds it when it is in the file too");
    assert_eq!(get_hidden_annotations(&rig.db, &file.key).unwrap(), ["GONE2345"]);

    // Two files: writing into one, as a PDF viewer does, leaves the other as it was.
    let original = rig.get(&pdf);
    assert_eq!(path(file).parent().unwrap(), rig.root.join("storage").join(&file.key));
    assert_eq!(std::fs::read_dir(path(file).parent().unwrap()).unwrap().count(), 1);
    std::fs::write(path(&original), "annotated").unwrap();
    assert_eq!(std::fs::read_to_string(path(file)).unwrap(), "paper.pdf");
    assert_eq!(get_annotations(&rig.db, &pdf).unwrap()[0]["id"], "MARK2345");
}

#[test]
fn notes_and_agent_files_come_along_only_when_asked() {
    let rig = Rig::new();
    let paper = rig.paper();
    let options = |keys: &[&String]| {
        let keys: Vec<String> = keys.iter().map(|key| key.to_string()).collect();
        let found = options_for(&rig.db, &keys).unwrap();
        (found.notes, found.agent_files)
    };
    rig.file(Some(&paper), "data.md", "text/markdown", "imported_file");
    assert_eq!(options(&[&paper]), (false, false));
    let with_note = rig.item(json!({ "itemType": "book", "title": "With a note" }));
    let in_trash = rig.item(json!({ "itemType": "note", "note": "<p>private</p>", "parentItem": with_note }));
    assert_eq!(options(&[&paper, &with_note]), (true, false));
    rig.db.execute("UPDATE items SET deleted = 1 WHERE key = ?", &[SqlValue::Text(in_trash)]).unwrap();
    assert_eq!(options(&[&paper, &with_note]), (false, false), "a note in the trash is not copied");
    rig.file(Some(&paper), "AGENTS.md", "text/markdown", "imported_file");
    assert_eq!(options(&[&with_note, &paper]), (false, true));
    rig.item(json!({ "itemType": "note", "note": "<p>private</p>", "parentItem": paper }));
    assert_eq!(options(&[&paper]), (true, true));
    let (noted, described) = (rig.paper(), rig.paper());
    rig.item(json!({ "itemType": "note", "note": "<p>private</p>", "parentItem": noted }));
    rig.file(Some(&described), "AGENTS.md", "text/markdown", "imported_file");
    assert_eq!(options(&[&noted, &described]), (true, true));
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
    assert_eq!(options(&[&note]), (true, false));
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
    assert_eq!((again.keys, again.existing), (vec![copy.clone()], vec![paper.clone()]));
    assert_eq!(rig.copy(&copy, &mine, ALL).keys, [paper.as_str()]);
    assert_eq!(rig.count(), items);

    // Between two groups the copy holds the link, and the original finds it too.
    let third = rig.copy(&copy, &other, ALL).keys.remove(0);
    assert_eq!(rig.copy(&copy, &other, ALL).keys, [third.as_str()]);
    assert_eq!(rig.copy(&third, &group, ALL).keys, [copy.as_str()]);
    let fourth = rig.group(3, true, true);
    let twice = copy_items_with_fs(&rig.db, &NativeFs, &[copy.clone(), copy.clone()], &fourth, ALL, None, &rig.env).unwrap();
    assert_eq!((twice.copied, twice.existing), (1, vec![copy.clone()]));
    // A link to a group stays when another one is added, and a copy in the trash does not count.
    rig.patch(&copy, json!({ "deleted": 1 }));
    let fresh = rig.copy(&paper, &group, ALL);
    assert!(fresh.existing.is_empty() && fresh.keys[0] != copy);
    assert_eq!(same_as(&rig.get(&paper).data).len(), 2);
    // Zotero writes a single link as text.
    let single = json!({ "relations": { SAME_AS: "http://zotero.org/groups/1/items/AAAA2222" } });
    assert_eq!(same_as(single.as_object().unwrap()), ["http://zotero.org/groups/1/items/AAAA2222"]);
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
            rig.children(from).iter().map(|child| {
                let copier = Copier::new(&rig.db, &NativeFs, to.library_id, ALL, &rig.env).unwrap();
                copier.linked_copies(child).unwrap().remove(0)
            }).collect();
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
    view.rename = false;
    let own = |rig: &Rig, item: &Source| path(item).starts_with(rig.root.join("storage"));
    let paper = rig.paper();
    for (name, kind, mode) in [
        ("paper.pdf", "application/pdf", "imported_file"),
        ("page.html", "text/html", "imported_url"),
        ("AGENTS.md", "text/markdown", "imported_file"),
        ("from-the-web.pdf", "application/pdf", "imported_url"),
        ("manual.html", "text/html", "imported_file"),
    ] {
        rig.file(Some(&paper), name, kind, mode);
    }
    // A copy keeps its name, also when new files are named after their paper.
    rig.env.storage_view.as_mut().unwrap().rename = true;
    let in_group = rig.copy(&paper, &rig.group(1, true, true), ALL).keys.remove(0);
    assert!(rig.children(&in_group).iter().all(|file| own(&rig, file) && file.link_mode != "linked_file"));

    rig.patch(&paper, json!({ "relations": {} }));
    let back = rig.copy(&in_group, &CopyTarget { library_id: USER_LIBRARY, collection: None }, ALL).keys.remove(0);
    let mut names = Vec::new();
    for file in rig.children(&back) {
        // The original has the name in the folder already.
        let name = path(&file).file_name().unwrap().to_str().unwrap().replace(" (2)", "");
        assert_eq!(own(&rig, &file), ["page.html", "AGENTS.md"].contains(&name.as_str()), "{:?}", file.path);
        names.push(name);
    }
    names.sort();
    assert_eq!(names, ["AGENTS.md", "from-the-web.pdf", "manual.html", "page.html", "paper.pdf"]);
}

#[test]
fn a_move_takes_every_file_or_leaves_the_item_where_it_is() {
    let mut rig = Rig::new();
    let folder = rig.root.join("papers");
    let view = rig.env.storage_view.as_mut().unwrap();
    view.dir = Some(folder.to_string_lossy().into_owned());
    (view.auto, view.linked, view.allowed_ext) = (true, true, Vec::new());
    (view.delete_files, view.prune_empty_dirs) = (true, true);
    let group = rig.group(1, true, true).library_id;
    let move_it = |rig: &Rig, paper: &str| move_item_with_fs(&rig.db, &NativeFs, paper, group, &rig.env);
    let files_in = |folder: &Path| std::fs::read_dir(folder).map_or(0, |files| files.count());

    // Zinc saved the file in the folder that the user chose. It does not stay behind there.
    let add = |rig: &Rig, paper: &str| {
        let source = rig.root.join("new.pdf");
        std::fs::write(&source, "pdf").unwrap();
        let request = AddFileRequest {
            path: Some(source.to_string_lossy().into_owned()),
            content_type: Some("application/pdf".to_owned()),
            parent_key: Some(paper.to_owned()),
            ..AddFileRequest::default()
        };
        key_of(&add_file_with(&rig.db, &NativeFs, &request, None, &rig.env).unwrap()).unwrap()
    };
    let paper = rig.paper();
    let file = add(&rig, &paper);
    assert!(path(&rig.get(&file)).starts_with(&folder));
    let moved = move_it(&rig, &paper).unwrap();
    assert_eq!((moved.len(), files_in(&folder)), (2, 0));
    assert!(path(&rig.get(&moved[1].1)).exists());

    // Nothing links to an original that is gone, in neither direction.
    let back = move_item_with_fs(&rig.db, &NativeFs, &moved[0].1, USER_LIBRARY, &rig.env).unwrap();
    assert_eq!(back.len(), 2);
    for (_, copy) in &back {
        assert!(same_as(&rig.get(copy).data).is_empty());
    }

    let paper = rig.paper();
    let file = add(&rig, &paper);
    std::fs::remove_file(path(&rig.get(&file))).unwrap();
    assert!(move_it(&rig, &paper).is_err());
    assert_eq!(rig.children(&paper).len(), 1);
    assert!(same_as(&rig.get(&paper).data).is_empty());
    let papers = rig.db.query_rows("SELECT key FROM items WHERE parent_key IS NULL", &[]).unwrap();
    assert_eq!(papers.len(), 2, "no half copy stays");
}

#[test]
fn a_move_leaves_the_folder_of_a_linked_file_alone() {
    let rig = Rig::new();
    let paper = rig.paper();
    let file = rig.file(Some(&paper), "paper.pdf", "application/pdf", "imported_file");
    // A linked file can be in the storage of Zotero, in a folder with the same key.
    let folder = rig.root.join("zotero").join(&file);
    std::fs::create_dir_all(&folder).unwrap();
    for name in ["paper.pdf", "mine.txt"] {
        std::fs::write(folder.join(name), name).unwrap();
    }
    let linked = folder.join("paper.pdf").to_string_lossy().into_owned();
    rig.db.execute(
        "UPDATE attachments SET path = ?, link_mode = 'linked_file' WHERE item_key = ?",
        &[SqlValue::Text(linked), SqlValue::Text(file)],
    ).unwrap();
    let group = rig.group(1, true, true).library_id;
    assert_eq!(move_item_with_fs(&rig.db, &NativeFs, &paper, group, &rig.env).unwrap().len(), 2);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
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
    let page = rig.file(Some(&bad), "page.html", "text/html", "imported_url");
    std::fs::write(path(&rig.get(&page)).with_file_name("figure.png"), "png").unwrap();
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
    let report = copy_items_with_fs(&rig.db, &NativeFs, &keys, &group, ALL, None, &rig.env).unwrap();
    assert_eq!((report.keys.len(), report.problems.len()), (1, 2), "{report:?}");
    assert_eq!((rig.count(), folders()), (before.0 + 1, before.1));
    assert!(same_as(&rig.get(&bad).data).is_empty());
}

#[test]
fn a_file_or_note_is_copied_only_with_its_item() {
    let rig = Rig::new();
    let group = rig.group(98, true, true);
    let paper = rig.paper();
    let pdf = rig.file(Some(&paper), "a.pdf", "application/pdf", "imported_file");
    let loose = rig.file(None, "b.bin", "application/pdf", "imported_file");
    let before = rig.count();
    let copy = |keys: &[&String]| {
        let keys: Vec<String> = keys.iter().map(|key| (*key).clone()).collect();
        copy_items_with_fs(&rig.db, &NativeFs, &keys, &group, CopyOptions::default(), None, &rig.env).unwrap()
    };

    let report = copy(&[&pdf]);
    assert_eq!(report, CopyReport { parts_left_out: 1, ..Default::default() });
    assert_eq!(rig.count(), before);

    let report = copy(&[&paper, &pdf, &loose]);
    assert_eq!((report.copied, report.parts_left_out, report.problems.len()), (2, 0, 0));
    let copies: Vec<Source> = report.keys.iter().map(|key| rig.get(key)).collect();
    assert!(copies.iter().all(|copy| copy.library_id == group.library_id));
    assert_eq!(copies[1].content_type.as_deref(), Some("application/pdf"));
}

#[test]
fn refused_targets_change_nothing() {
    let rig = Rig::new();
    let paper = rig.paper();
    let group = rig.group(1, true, true);
    let mine = create_collection(&rig.db, "Mine", None, None, CreateCollectionOptions::default()).unwrap().key;
    let items = rig.count();
    let run = |target: &CopyTarget| copy_items_with_fs(&rig.db, &NativeFs, std::slice::from_ref(&paper), target, ALL, None, &rig.env);
    assert!(run(&rig.group(2, false, false)).unwrap_err().to_string().contains("read-only"));
    assert!(run(&CopyTarget { collection: Some(mine), ..group }).is_err());
    let same = run(&CopyTarget { library_id: USER_LIBRARY, collection: None }).unwrap();
    assert_eq!(same.problems, ["the item is in this library already"]);
    assert_eq!(rig.count(), items);
}

mod existing_copies {
    use super::super::existing::{find_differences, Choice, Difference, Keep, PartKind, Update};
    use super::*;

    const MERGE: Update = Update::Merge(Vec::new());

    /// A paper with a PDF, a note and AI notes, its copy in a group, and changes on both sides.
    struct Pair {
        rig: Rig,
        paper: String,
        pdf: String,
        note: String,
        copy: String,
        group: CopyTarget,
    }

    impl Pair {
        fn new() -> Self {
            let rig = Rig::new();
            let paper = rig.paper();
            let pdf = rig.file(Some(&paper), "paper.pdf", "application/pdf", "imported_file");
            let note = rig.item(json!({ "itemType": "note", "note": "<p>one</p>", "parentItem": paper }));
            rig.file(Some(&paper), "AGENTS.md", "text/markdown", "imported_file");
            let group = rig.group(1, true, true);
            let copy = rig.copy(&paper, &group, ALL).keys.remove(0);
            Self { rig, paper, pdf, note, copy, group }
        }

        fn write(&self, key: &str, text: &str) {
            std::fs::write(path(&self.rig.get(key)), text).unwrap();
        }

        /// The copy's child that was copied from this one.
        fn twin(&self, key: &str) -> String {
            let copier = Copier::new(&self.rig.db, &NativeFs, self.group.library_id, ALL, &self.rig.env).unwrap();
            copier.linked_copies(&self.rig.get(key)).unwrap().remove(0)
        }

        fn update(&self, options: CopyOptions, update: &Update) -> CopyReport {
            let keys = [self.paper.clone()];
            copy_items_with_fs(&self.rig.db, &NativeFs, &keys, &self.group, options, Some(update), &self.rig.env).unwrap()
        }

        fn differences(&self, options: CopyOptions) -> Vec<Difference> {
            let keys = [self.paper.clone()];
            find_differences(&self.rig.db, &NativeFs, &keys, self.group.library_id, options, &self.rig.env).unwrap()
        }

        fn choose(&self, part: &str, keep: Keep) -> Choice {
            Choice { item: self.paper.clone(), part: part.into(), keep }
        }

        /// What the copy has: texts of the notes, contents of the files, addresses of the links.
        fn pieces(&self) -> Vec<String> {
            let mut all: Vec<String> = self.rig.children(&self.copy).iter().map(content).collect();
            all.sort();
            all
        }
    }

    fn content(item: &Source) -> String {
        match (item.item_type.as_str(), item.link_mode.as_str()) {
            ("note", _) => item.data["note"].as_str().unwrap().into(),
            (_, "linked_url") => item.data["url"].as_str().unwrap().into(),
            _ => std::fs::read_to_string(path(item)).unwrap(),
        }
    }

    #[test]
    fn a_fresh_copy_does_not_differ_and_stays_as_it_is() {
        let pair = Pair::new();
        let before = (pair.rig.count(), pair.rig.get(&pair.copy).date_modified, pair.pieces());
        assert_eq!(pair.differences(ALL), []);
        for update in [&MERGE, &Update::Overwrite] {
            let report = pair.update(ALL, update);
            assert_eq!((report.existing.len(), report.updated), (1, 0), "{report:?}");
            assert_eq!((pair.rig.count(), pair.rig.get(&pair.copy).date_modified, pair.pieces()), before);
        }
    }

    #[test]
    fn merging_adds_what_is_missing() {
        let pair = Pair::new();
        let rig = &pair.rig;
        rig.patch(&pair.copy, json!({ "tags": [{ "tag": "mine" }], "DOI": "", "creators": [] }));
        rig.item(json!({ "itemType": "note", "note": "<p>two</p>", "parentItem": pair.paper }));
        rig.item(json!({ "itemType": "note", "note": "<p>theirs</p>", "parentItem": pair.copy }));
        rig.item(json!({ "itemType": "attachment", "linkMode": "linked_url", "title": "Page", "url": "https://example.org", "parentItem": pair.paper }));
        let mark = |id: &str, text: &str| json!({ "id": id, "type": "highlight", "text": text });
        upsert_annotations(&rig.db, &pair.pdf, &[mark("MARK2345", "both"), mark("MARK2346", "new")]).unwrap();
        upsert_annotations(&rig.db, &pair.twin(&pair.pdf), &[mark("MARK2347", "both"), mark("MARK2348", "own")]).unwrap();

        assert_eq!(pair.differences(ALL), [], "nothing to decide");
        let report = pair.update(CopyOptions::default(), &MERGE);
        assert_eq!((report.updated, report.notes_left_out), (1, 1), "the note that is there already does not count");
        assert_eq!(pair.pieces(), ["<p>one</p>", "<p>theirs</p>", "AGENTS.md", "https://example.org", "paper.pdf"]);
        assert_eq!(rig.get(&pair.copy).data["DOI"], "10.1000/1");
        assert_eq!(rig.get(&pair.copy).data["creators"][0]["lastName"], "Lovelace");
        let tags = rig.get(&pair.copy).data["tags"].as_array().unwrap().iter().map(|tag| tag["tag"].clone()).collect::<Vec<_>>();
        assert_eq!(tags, ["mine", "qubits", "auto"]);
        let mut marks: Vec<_> = get_annotations(&rig.db, &pair.twin(&pair.pdf)).unwrap().iter().map(|a| a["text"].clone()).collect();
        marks.sort_by_key(Value::to_string);
        assert_eq!(marks, ["both", "new", "own"]);

        assert_eq!(pair.update(ALL, &MERGE).updated, 1);
        assert_eq!(pair.pieces().iter().filter(|piece| piece.as_str() == "<p>two</p>").count(), 1);
        assert_eq!(pair.update(ALL, &MERGE).updated, 0, "the second time there is nothing to add");
    }

    #[test]
    fn an_annotation_that_was_changed_on_one_side_is_there_once() {
        let pair = Pair::new();
        let rig = &pair.rig;
        let mark = |id: &str, page: i32, comment: &str| {
            json!({ "id": id, "type": "highlight", "text": "nice", "comment": comment, "position": { "pageIndex": page } })
        };
        upsert_annotations(&rig.db, &pair.pdf, &[mark("MARK2345", 1, "old"), mark("MARK2346", 2, "old")]).unwrap();
        pair.update(ALL, &MERGE);
        let twin = pair.twin(&pair.pdf);
        let comments = || get_annotations(&rig.db, &twin).unwrap().iter().map(|a| a["comment"].clone()).collect::<Vec<_>>();
        assert_eq!(comments(), ["old", "old"]);

        // One has another comment, the other one lies somewhere else.
        upsert_annotations(&rig.db, &pair.pdf, &[mark("MARK2345", 1, "new"), mark("MARK2346", 3, "new")]).unwrap();
        assert_eq!(pair.update(ALL, &MERGE).updated, 0);
        assert_eq!(comments(), ["old", "old"]);
        assert_eq!(pair.update(ALL, &Update::Overwrite).updated, 1);
        assert_eq!(comments(), ["new", "new"]);
        assert_eq!(pair.update(ALL, &Update::Overwrite).updated, 0);

        // Zotero gives the annotation of a copy another key.
        upsert_annotations(&rig.db, &twin, &[mark("MARK2347", 4, "theirs")]).unwrap();
        upsert_annotations(&rig.db, &pair.pdf, &[mark("MARK2348", 4, "mine")]).unwrap();
        assert_eq!(pair.update(ALL, &MERGE).updated, 0);
        assert_eq!(pair.update(ALL, &Update::Overwrite).updated, 1);
        assert_eq!(comments(), ["new", "new", "mine"]);
    }

    #[test]
    fn a_copy_that_keeps_its_item_type_gets_only_fields_of_that_type() {
        let pair = Pair::new();
        let rig = &pair.rig;
        rig.patch(&pair.copy, json!({ "itemType": "book" }));
        rig.patch(&pair.paper, json!({ "publicationTitle": "Journal", "volume": "7", "abstractNote": "Text" }));
        assert!(pair.differences(ALL).iter().any(|d| d.part == "itemType"));
        pair.update(ALL, &MERGE);
        let copy = rig.get(&pair.copy);
        assert_eq!((copy.item_type.as_str(), &copy.data["volume"], &copy.data["abstractNote"]), ("book", &json!("7"), &json!("Text")));
        assert!(!copy.data.contains_key("publicationTitle"), "{:?}", copy.data);

        pair.update(ALL, &Update::Merge(vec![pair.choose("itemType", Keep::New)]));
        let copy = rig.get(&pair.copy);
        assert_eq!((copy.item_type.as_str(), &copy.data["publicationTitle"]), ("journalArticle", &json!("Journal")));
    }

    #[test]
    fn differences_are_listed_and_the_user_decides_each() {
        let pair = Pair::new();
        let rig = &pair.rig;
        rig.patch(&pair.copy, json!({ "title": "My title", "abstractNote": "only here", "volume": "7" }));
        rig.patch(&pair.paper, json!({ "volume": "8" }));
        rig.patch(&pair.note, json!({ "note": "<p>changed</p>" }));
        pair.write(&pair.pdf, "annotated");

        let found = pair.differences(ALL);
        let list: Vec<_> = found.iter().map(|d| (d.part.as_str(), d.kind, d.existing.value.clone(), d.new.value.clone())).collect();
        assert_eq!(list.len(), 4, "{list:?}");
        for expected in [
            ("title", PartKind::Field, json!("My title"), json!("A paper")),
            ("volume", PartKind::Field, json!("7"), json!("8")),
            (pair.note.as_str(), PartKind::Note, json!("<p>one</p>"), json!("<p>changed</p>")),
            (pair.pdf.as_str(), PartKind::File, json!("paper.pdf"), json!("paper.pdf")),
        ] {
            assert!(list.contains(&expected), "{expected:?} in {list:?}");
        }
        assert!(found.iter().all(|d| d.item == pair.paper));
        let keys: Vec<_> = found.iter().map(|d| (d.new.key.clone(), d.existing.key.clone())).collect();
        for pair_of_keys in [(pair.paper.clone(), pair.copy.clone()), (pair.pdf.clone(), pair.twin(&pair.pdf))] {
            assert!(keys.contains(&pair_of_keys), "{keys:?}");
        }
        assert!(!pair.differences(CopyOptions::default()).iter().any(|d| d.kind == PartKind::Note));

        // Without a choice the copy stays as it is.
        assert_eq!(pair.update(ALL, &MERGE).updated, 0);
        assert_eq!((pair.pieces(), &rig.get(&pair.copy).data["title"]), (vec!["<p>one</p>".into(), "AGENTS.md".into(), "paper.pdf".into()], &json!("My title")));

        let old_note = pair.twin(&pair.note);
        rig.db.execute("UPDATE items SET date_added = '2020-01-01T00:00:00Z' WHERE key = ?", &[SqlValue::Text(old_note.clone())]).unwrap();
        let choices = vec![pair.choose("title", Keep::New), pair.choose(&pair.note, Keep::New), pair.choose(&pair.pdf, Keep::Both)];
        assert_eq!(pair.update(ALL, &Update::Merge(choices)).updated, 1);
        assert_eq!(pair.pieces(), ["<p>changed</p>", "AGENTS.md", "annotated", "paper.pdf"]);
        let copy = rig.get(&pair.copy).data;
        assert_eq!((&copy["title"], &copy["volume"], &copy["abstractNote"]), (&json!("A paper"), &json!("7"), &json!("only here")));
        let trashed = get_item_detail(&rig.db, &old_note).unwrap().unwrap().data;
        assert_eq!((&trashed["deleted"], &trashed["note"]), (&json!(1), &json!("<p>one</p>")), "the old note is in the trash");
        let new_note = rig.children(&pair.copy).into_iter().find(|child| child.item_type == "note").unwrap();
        let added = &get_item_detail(&rig.db, &new_note.key).unwrap().unwrap().data["dateAdded"];
        assert_eq!(added, "2020-01-01T00:00:00Z", "the new note takes the place of the old one");

        // Both files are there, so only the volume is left. A later change is compared with the later file.
        assert_eq!(pair.differences(ALL).iter().map(|d| d.part.as_str()).collect::<Vec<_>>(), ["volume"]);
        pair.write(&pair.pdf, "annotated again");
        let choice = vec![pair.choose(&pair.pdf, Keep::New)];
        pair.update(ALL, &Update::Merge(choice));
        assert_eq!(pair.pieces(), ["<p>changed</p>", "AGENTS.md", "annotated again", "paper.pdf"]);
    }

    #[test]
    fn overwriting_makes_the_copy_like_the_original() {
        let pair = Pair::new();
        let rig = &pair.rig;
        rig.patch(&pair.copy, json!({ "title": "My title", "abstractNote": "only here", "tags": [{ "tag": "mine" }] }));
        rig.patch(&pair.twin(&pair.pdf), json!({ "title": "Renamed" }));
        let own = rig.item(json!({ "itemType": "note", "note": "<p>theirs</p>", "parentItem": pair.copy }));
        rig.patch(&pair.note, json!({ "note": "<p>changed</p>" }));

        // Notes are not asked for, so all of them stay.
        let report = pair.update(CopyOptions::default(), &Update::Overwrite);
        assert_eq!((report.updated, report.notes_left_out), (1, 1));
        assert_eq!(pair.pieces(), ["<p>one</p>", "<p>theirs</p>", "AGENTS.md", "paper.pdf"]);
        let copy = rig.get(&pair.copy);
        assert_eq!((&copy.data["title"], &copy.data["abstractNote"]), (&json!("A paper"), &json!("")));
        assert_eq!(copy.data["tags"], rig.get(&pair.paper).data["tags"]);
        assert_eq!(rig.get(&pair.twin(&pair.pdf)).data["title"], "My paper.pdf");

        assert_eq!(pair.update(ALL, &Update::Overwrite).updated, 1);
        assert_eq!(pair.pieces(), ["<p>changed</p>", "AGENTS.md", "paper.pdf"]);
        assert_eq!(get_item_detail(&rig.db, &own).unwrap().unwrap().data["deleted"], 1);
        assert_eq!((pair.update(ALL, &Update::Overwrite).updated, pair.differences(ALL)), (0, Vec::new()));

        // One change is enough, also when it is only a field that the original does not have.
        for patch in [json!({ "title": "My title" }), json!({ "abstractNote": "only here" })] {
            rig.patch(&pair.copy, patch);
            assert_eq!(pair.update(ALL, &Update::Overwrite).updated, 1);
        }

        // Another item type has other fields.
        rig.patch(&pair.paper, json!({ "itemType": "book", "publisher": "Press" }));
        pair.update(ALL, &Update::Overwrite);
        let copy = rig.get(&pair.copy);
        assert_eq!((copy.item_type.as_str(), &copy.data["publisher"], &copy.data["title"]), ("book", &json!("Press"), &json!("A paper")));
    }

    #[test]
    fn ai_notes_that_are_not_asked_for_are_not_compared() {
        let pair = Pair::new();
        let agents = pair.rig.children(&pair.paper).into_iter().find(Source::is_agent_file).unwrap().key;
        for key in [&pair.pdf, &agents] {
            pair.write(key, "changed");
        }
        let parts = |options| pair.differences(options).into_iter().map(|d| d.part).collect::<Vec<_>>();
        assert_eq!(parts(CopyOptions::default()), [pair.pdf.as_str()]);
        assert_eq!(parts(ALL), [pair.pdf.as_str(), agents.as_str()]);
    }

    #[test]
    fn links_are_compared_by_their_address() {
        let pair = Pair::new();
        let rig = &pair.rig;
        let link = |parent: &str, url: &str| {
            rig.item(json!({ "itemType": "attachment", "linkMode": "linked_url", "title": "Page", "url": url, "parentItem": parent }))
        };
        let changed = link(&pair.paper, "https://example.org/a");
        pair.update(ALL, &MERGE);
        rig.patch(&changed, json!({ "url": "https://example.org/b" }));
        let found = pair.differences(ALL);
        assert_eq!(found.len(), 1);
        assert_eq!((&found[0].part, found[0].kind), (&changed, PartKind::File));
        assert_eq!((&found[0].existing.value, &found[0].new.value), (&json!("https://example.org/a"), &json!("https://example.org/b")));

        // A stored page is not the same as a link to it.
        let page = rig.file(Some(&pair.copy), "page.html", "text/html", "imported_url");
        rig.patch(&page, json!({ "url": "https://example.org/c" }));
        link(&pair.paper, "https://example.org/c");
        pair.update(ALL, &Update::Merge(vec![pair.choose(&changed, Keep::New)]));
        assert_eq!(
            pair.pieces(),
            ["<p>one</p>", "AGENTS.md", "https://example.org/b", "https://example.org/c", "page.html", "paper.pdf"]
        );
    }

    #[test]
    fn files_of_the_copy_stay_when_the_original_cannot_be_read() {
        let pair = Pair::new();
        let rig = &pair.rig;
        let own = |copy: &str| {
            rig.file(Some(copy), "theirs.pdf", "application/pdf", "imported_file");
            rig.item(json!({ "itemType": "note", "note": "<p>theirs</p>", "parentItem": copy }));
        };
        own(&pair.copy);
        std::fs::remove_file(path(&rig.get(&pair.pdf))).unwrap();
        assert_eq!(pair.differences(ALL), []);
        let report = pair.update(ALL, &Update::Overwrite);
        assert_eq!(report.files_missing, 1);
        assert_eq!(pair.pieces(), ["<p>one</p>", "AGENTS.md", "paper.pdf", "theirs.pdf"], "only the note goes");

        // That says nothing about the next paper: all of its files can be read.
        let second = rig.paper();
        let second_copy = rig.copy(&second, &pair.group, ALL).keys.remove(0);
        own(&second_copy);
        let keys = [pair.paper.clone(), second];
        let run = || copy_items_with_fs(&rig.db, &NativeFs, &keys, &pair.group, ALL, Some(&Update::Overwrite), &rig.env).unwrap();
        run();
        assert!(rig.children(&second_copy).is_empty());

        // The same when the group does not take files any more.
        own(&second_copy);
        rig.file(Some(&pair.paper), "new.pdf", "application/pdf", "imported_file");
        rig.group(1, true, false);
        assert!(run().files_not_allowed > 0);
        assert!(rig.children(&second_copy).is_empty());
    }

    /// The person changed a note, and keeps the old text in a second one.
    #[test]
    fn replacing_keeps_what_the_original_still_has() {
        for overwrite in [true, false] {
            let pair = Pair::new();
            pair.rig.patch(&pair.note, json!({ "note": "<p>changed</p>" }));
            pair.rig.item(json!({ "itemType": "note", "note": "<p>one</p>", "parentItem": pair.paper }));
            let merge = Update::Merge(vec![pair.choose(&pair.note, Keep::New)]);
            pair.update(ALL, if overwrite { &Update::Overwrite } else { &merge });
            assert_eq!(pair.pieces(), ["<p>changed</p>", "<p>one</p>", "AGENTS.md", "paper.pdf"], "{overwrite}");
        }
    }

    #[test]
    fn a_failed_update_leaves_the_copy_as_it_was() {
        let pair = Pair::new();
        let rig = &pair.rig;
        rig.patch(&pair.paper, json!({ "title": "New title" }));
        rig.item(json!({ "itemType": "note", "note": "<p>two</p>", "parentItem": pair.paper }));
        rig.file(Some(&pair.paper), "new.pdf", "application/pdf", "imported_file");
        rig.db.execute(
            "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES('MARK2345', ?, 'broken', '')",
            &[SqlValue::Text(pair.pdf.clone())],
        ).unwrap();
        let before = (rig.count(), pair.pieces());
        let report = pair.update(ALL, &Update::Overwrite);
        assert_eq!((report.problems.len(), report.updated, report.files.len()), (1, 0, 0));
        assert_eq!((rig.count(), pair.pieces()), before);
        assert_eq!(rig.get(&pair.copy).data["title"], "A paper");
    }

    #[test]
    fn a_note_without_a_paper_is_updated_in_its_collections() {
        let rig = Rig::new();
        let mut group = rig.group(1, true, true);
        let shelf = create_collection(&rig.db, "Shelf", None, Some(group.library_id), CreateCollectionOptions::default()).unwrap().key;
        group.collection = Some(shelf.clone());
        let note = rig.item(json!({ "itemType": "note", "note": "<p>one</p>" }));
        let copy = rig.copy(&note, &group, ALL).keys.remove(0);
        rig.patch(&note, json!({ "note": "<p>two</p>" }));
        let keys = [note.clone()];
        let run = |update: &Update| {
            let target = CopyTarget { collection: None, ..group.clone() };
            copy_items_with_fs(&rig.db, &NativeFs, &keys, &target, ALL, Some(update), &rig.env).unwrap()
        };
        let on_shelf = || {
            let rows = rig.db.query_rows("SELECT i.data FROM items i JOIN collection_items c ON c.item_key = i.key WHERE i.deleted = 0", &[]);
            let mut notes: Vec<String> = rows.unwrap().iter()
                .map(|row| serde_json::from_str::<Value>(row.get_str("data").unwrap()).unwrap()["note"].as_str().unwrap().to_owned()).collect();
            notes.sort();
            notes
        };
        let found = find_differences(&rig.db, &NativeFs, &keys, group.library_id, ALL, &rig.env).unwrap();
        assert_eq!((found.len(), &found[0].part), (1, &note));
        assert_eq!((run(&MERGE).updated, on_shelf()), (0, vec!["<p>one</p>".to_owned()]));
        let both = Update::Merge(vec![Choice { item: note.clone(), part: note.clone(), keep: Keep::Both }]);
        assert_eq!((run(&both).updated, on_shelf()), (1, vec!["<p>one</p>".to_owned(), "<p>two</p>".to_owned()]));
        assert_eq!((run(&both).updated, run(&Update::Overwrite).updated), (0, 1));
        assert_eq!(on_shelf(), ["<p>two</p>"]);
        assert_eq!(get_item_detail(&rig.db, &copy).unwrap().unwrap().data["deleted"], 1);
    }
}

#[path = "stops.rs"]
mod stops;
