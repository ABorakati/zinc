// Ported from core/test/zotero-db/{writer,itemtype}.test.ts. Included into `writer::tests` with `include!`,
// so it shares that module's helpers (`create_minimal_zotero_dir`, `opts`, `obj`, ...).

fn raw(dir: &Path) -> Connection {
    Connection::open(dir.join("zotero.sqlite")).unwrap()
}

fn count(dir: &Path, sql: &str, key: &str) -> i64 {
    raw(dir).query_row(sql, [key], |r| r.get(0)).unwrap()
}

fn count0(dir: &Path, sql: &str) -> i64 {
    raw(dir).query_row(sql, [], |r| r.get(0)).unwrap()
}

fn wi(key: &str, data: Value) -> ZoteroWrite {
    ZoteroWrite {
        entity_type: EntityType::Item,
        op: WriteOp::Upsert,
        key: key.into(),
        data: Some(obj(data)),
        file: None,
        baseline: None,
    }
}

fn wc(key: &str, data: Value) -> ZoteroWrite {
    ZoteroWrite {
        entity_type: EntityType::Collection,
        ..wi(key, data)
    }
}

fn wa(key: &str, data: Value) -> ZoteroWrite {
    ZoteroWrite {
        entity_type: EntityType::Annotation,
        ..wi(key, data)
    }
}

fn wop(entity_type: EntityType, op: WriteOp, key: &str) -> ZoteroWrite {
    ZoteroWrite {
        entity_type,
        op,
        key: key.into(),
        data: None,
        file: None,
        baseline: None,
    }
}

fn apply_ok(writer: &ZoteroDbWriter, writes: Vec<ZoteroWrite>) -> Vec<ZoteroWriteResult> {
    writer.apply(&writes).unwrap().results
}

fn item_fields(dir: &Path, key: &str) -> BTreeMap<String, String> {
    let conn = raw(dir);
    let mut st = conn
        .prepare(
            "SELECT f.fieldName, v.value FROM itemData d
             JOIN items i ON i.itemID = d.itemID
             JOIN fieldsCombined f ON f.fieldID = d.fieldID
             JOIN itemDataValues v ON v.valueID = d.valueID
             WHERE i.key = ?",
        )
        .unwrap();
    st.query_map([key], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })
    .unwrap()
    .map(|x| x.unwrap())
    .collect()
}

fn fm(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn item_creators(dir: &Path, key: &str) -> Vec<(String, String, String, i64)> {
    let conn = raw(dir);
    let mut st = conn
        .prepare(
            "SELECT ct.creatorType, c.firstName, c.lastName, c.fieldMode FROM itemCreators ic
             JOIN items i ON i.itemID = ic.itemID
             JOIN creators c ON c.creatorID = ic.creatorID
             JOIN creatorTypes ct ON ct.creatorTypeID = ic.creatorTypeID
             WHERE i.key = ? ORDER BY ic.orderIndex",
        )
        .unwrap();
    st.query_map([key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(|x| x.unwrap())
        .collect()
}

struct Meta {
    type_name: String,
    version: i64,
    synced: i64,
    client_version: i64,
    date_modified: String,
    client_date_modified: String,
}

fn item_meta(dir: &Path, key: &str) -> Meta {
    raw(dir)
        .query_row(
            "SELECT t.typeName, i.version, i.synced, i.clientVersion, i.dateModified, i.clientDateModified
             FROM items i JOIN itemTypesCombined t ON t.itemTypeID = i.itemTypeID WHERE i.key = ?",
            [key],
            |r| {
                Ok(Meta {
                    type_name: r.get(0)?,
                    version: r.get(1)?,
                    synced: r.get(2)?,
                    client_version: r.get(3)?,
                    date_modified: r.get(4)?,
                    client_date_modified: r.get(5)?,
                })
            },
        )
        .unwrap()
}

fn reader_data(dir: &Path, entity_type: EntityType, key: &str) -> ZoteroJson {
    ZoteroDbReader::new(opts(dir))
        .changes_since(None)
        .unwrap()
        .upserts
        .into_iter()
        .find(|u| u.entity_type == entity_type && u.key == key)
        .unwrap_or_else(|| panic!("reader did not report {key}"))
        .data
}

fn set_synced_version(dir: &Path, key: &str, version: i64, date_modified: &str) {
    raw(dir)
        .execute(
            "UPDATE items SET version = ?, synced = 1, dateModified = ?, clientDateModified = ? WHERE key = ?",
            rusqlite::params![version, date_modified, date_modified, key],
        )
        .unwrap();
}

#[test]
fn parity_collection_rename_reparent_and_cycle_rejected() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let (a, b) = ("COLLAAAA", "COLLBBBB");

    let out = writer
        .apply(&[wc(
            a,
            json!({ "name": "ZN Parent", "parentCollection": false }),
        )])
        .unwrap();
    assert!(out.results[0].ok);
    assert_eq!(out.results[0].changed, Some(true));
    assert!(out.backup_path.contains("zotero-next-backups"));
    let (synced, version, client_version, name): (i64, i64, i64, String) = raw(&dir)
        .query_row(
            "SELECT synced, version, clientVersion, collectionName FROM collections WHERE key = ?",
            [a],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!((synced, version, name.as_str()), (0, 0, "ZN Parent"));
    assert!(
        client_version > 100,
        "library clientVersion starts at 100 and is bumped"
    );

    apply_ok(
        &writer,
        vec![wc(b, json!({ "name": "ZN Child", "parentCollection": a }))],
    );
    let child = reader_data(&dir, EntityType::Collection, b);
    assert_eq!(child["name"], "ZN Child");
    assert_eq!(child["parentCollection"], a);

    // rename + move to top level
    apply_ok(
        &writer,
        vec![wc(
            b,
            json!({ "name": "ZN Child 2", "parentCollection": false }),
        )],
    );
    let child = reader_data(&dir, EntityType::Collection, b);
    assert_eq!(child["name"], "ZN Child 2");
    assert!(!matches!(
        child.get("parentCollection"),
        Some(Value::String(_))
    ));

    // b is no longer below a, so a may move under b ...
    let r = apply_ok(
        &writer,
        vec![wc(a, json!({ "name": "ZN Parent", "parentCollection": b }))],
    );
    assert!(r[0].ok);
    // ... and then b below a would close a loop: rejected softly
    let r = apply_ok(
        &writer,
        vec![wc(b, json!({ "name": "x", "parentCollection": a }))],
    );
    assert!(!r[0].ok);
    assert!(r[0].error.as_deref().unwrap().contains("descendant"));
    // the rejected write left the tree untouched
    let parent_of_b: Option<i64> = raw(&dir)
        .query_row(
            "SELECT parentCollectionID FROM collections WHERE key = ?",
            [b],
            |r| r.get(0),
        )
        .unwrap();
    assert!(parent_of_b.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_item_roundtrip_stores_zotero_exact_values_and_noop_reapply() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let (ca, cb, key) = ("COLLAAAA", "COLLBBBB", "ART00001");
    apply_ok(
        &writer,
        vec![
            wc(ca, json!({ "name": "A" })),
            wc(cb, json!({ "name": "B", "parentCollection": ca })),
        ],
    );
    let data = json!({
        "itemType": "journalArticle",
        "title": "ZN test article",
        "date": "2024-04-16",
        "publicationTitle": "Journal of Tests",
        "DOI": "10.1234/zn.1",
        "abstractNote": "An <i>abstract</i> with \u{fc}n\u{ef}code",
        "extra": "PMID: 1\nanother line",
        "creators": [
            { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
            { "creatorType": "author", "firstName": "Grace", "lastName": "Hopper" },
            { "creatorType": "editor", "name": "Test Editorial Group" }
        ],
        "tags": [{ "tag": "zn-alpha" }, { "tag": "zn-auto", "type": 1 }],
        "collections": [ca, cb],
        "relations": {}
    });
    let r = apply_ok(&writer, vec![wi(key, data.clone())]);
    assert!(r[0].ok);
    assert_eq!(r[0].changed, Some(true));

    let back = reader_data(&dir, EntityType::Item, key);
    assert_eq!(back["title"], "ZN test article");
    assert_eq!(back["DOI"], "10.1234/zn.1");
    assert_eq!(
        back["abstractNote"],
        "An <i>abstract</i> with \u{fc}n\u{ef}code"
    );
    assert_eq!(back["extra"], "PMID: 1\nanother line");
    assert_eq!(back["creators"].as_array().unwrap().len(), 3);
    assert_eq!(back["creators"][2]["name"], "Test Editorial Group");
    assert_eq!(back["collections"].as_array().unwrap().len(), 2);

    let (synced, version, lib, date_added, client_dm): (i64, i64, i64, String, String) = raw(&dir)
        .query_row(
            "SELECT synced, version, libraryID, dateAdded, clientDateModified FROM items WHERE key = ?",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!((synced, version, lib), (0, 0, 1));
    assert_eq!(date_added, client_dm);
    // A new "Date Added" alone is a change for Zotero too.
    let mut moved = data.clone();
    moved["dateAdded"] = json!("2024-05-06T07:08:09Z");
    let r = apply_ok(&writer, vec![wi(key, moved.clone())]);
    assert_eq!(r[0].changed, Some(true));
    let stored = |sql: &str| raw(&dir).query_row(sql, [key], |r| r.get::<_, String>(0)).unwrap();
    assert_eq!(stored("SELECT dateAdded FROM items WHERE key = ?"), "2024-05-06 07:08:09");
    moved["dateAdded"] = json!("2024-05-06T07:08:09.500Z");
    assert_eq!(apply_ok(&writer, vec![wi(key, moved)])[0].changed, Some(false));
    assert_eq!(item_fields(&dir, key)["date"], "2024-04-16 2024-04-16");
    // The creator row exists; Zotero stores NULL in the *Normalized columns when normalising only changes ASCII case.
    assert_eq!(
        count0(
            &dir,
            "SELECT COUNT(*) FROM creators WHERE lastName = 'Lovelace' AND firstNameNormalized IS NULL"
        ),
        1
    );
    assert_eq!(
        count(
            &dir,
            "SELECT COUNT(*) FROM collectionItems WHERE itemID = (SELECT itemID FROM items WHERE key = ?)",
            key
        ),
        2
    );
    let tags: Vec<(String, i64)> = {
        let conn = raw(&dir);
        let mut st = conn
            .prepare(
                "SELECT t.name, it.type FROM itemTags it JOIN tags t ON t.tagID = it.tagID
                 WHERE it.itemID = (SELECT itemID FROM items WHERE key = ?) ORDER BY t.name",
            )
            .unwrap();
        st.query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|x| x.unwrap())
            .collect()
    };
    assert_eq!(
        tags,
        vec![("zn-alpha".to_owned(), 0), ("zn-auto".to_owned(), 1)]
    );

    // re-applying identical data is a no-op and does not bump the library clientVersion
    let lib_cv = |d: &Path| -> i64 {
        raw(d)
            .query_row(
                "SELECT clientVersion FROM libraries WHERE libraryID = 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let before = lib_cv(&dir);
    let r = apply_ok(&writer, vec![wi(key, data)]);
    assert!(r[0].ok);
    assert_eq!(r[0].changed, Some(false));
    assert_eq!(lib_cv(&dir), before);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_editing_removes_fields_creators_tags_collections_and_purges_orphans() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let (ca, cb, key) = ("COLLAAAA", "COLLBBBB", "ART00001");
    apply_ok(
        &writer,
        vec![
            wc(ca, json!({ "name": "A" })),
            wc(cb, json!({ "name": "B" })),
        ],
    );
    apply_ok(
        &writer,
        vec![wi(
            key,
            json!({
                "itemType": "journalArticle",
                "title": "ZN test article",
                "date": "2024-04-16",
                "publicationTitle": "Journal of Tests",
                "DOI": "10.1234/zn.1",
                "extra": "PMID: 1",
                "creators": [
                    { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
                    { "creatorType": "author", "firstName": "Grace", "lastName": "Hopper" }
                ],
                "tags": [{ "tag": "zn-alpha" }, { "tag": "zn-auto", "type": 1 }],
                "collections": [ca, cb]
            }),
        )],
    );
    let r = apply_ok(
        &writer,
        vec![wi(
            key,
            json!({
                "itemType": "journalArticle",
                "title": "ZN test article (edited)",
                "date": "April 2024",
                "publicationTitle": "Journal of Tests",
                "creators": [{ "creatorType": "author", "firstName": "Grace", "lastName": "Hopper" }],
                "tags": [{ "tag": "zn-alpha" }, { "tag": "zn-beta" }],
                "collections": [cb]
            }),
        )],
    );
    assert!(r[0].ok);
    assert_eq!(r[0].changed, Some(true));

    // removed fields are gone from itemData; the date is stored in Zotero's multipart form
    assert_eq!(
        item_fields(&dir, key),
        fm(&[
            ("title", "ZN test article (edited)"),
            ("date", "2024-04-00 April 2024"),
            ("publicationTitle", "Journal of Tests"),
        ])
    );
    // orphan tag and creator are purged, shared ones stay
    assert_eq!(
        count0(&dir, "SELECT COUNT(*) FROM tags WHERE name = 'zn-auto'"),
        0
    );
    assert_eq!(
        count0(&dir, "SELECT COUNT(*) FROM tags WHERE name = 'zn-beta'"),
        1
    );
    assert_eq!(
        count0(
            &dir,
            "SELECT COUNT(*) FROM creators WHERE lastName = 'Lovelace'"
        ),
        0
    );
    assert_eq!(
        count0(
            &dir,
            "SELECT COUNT(*) FROM creators WHERE lastName = 'Hopper'"
        ),
        1
    );
    assert_eq!(
        count(
            &dir,
            "SELECT COUNT(*) FROM collectionItems WHERE itemID = (SELECT itemID FROM items WHERE key = ?)",
            key
        ),
        1
    );
    let back = reader_data(&dir, EntityType::Item, key);
    assert_eq!(back["creators"].as_array().unwrap().len(), 1);
    assert_eq!(back["date"], "April 2024");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_editing_synced_item_keeps_version_and_flags_unsynced() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let key = "REAL0001";
    let base = json!({ "itemType": "book", "title": "Real title", "publisher": "Press" });
    apply_ok(&writer, vec![wi(key, base)]);
    set_synced_version(&dir, key, 41, "2024-01-01 00:00:00");

    let r = apply_ok(
        &writer,
        vec![wi(
            key,
            json!({ "itemType": "book", "title": "ZN edited real title", "publisher": "Press" }),
        )],
    );
    assert_eq!(r[0].changed, Some(true));
    let m = item_meta(&dir, key);
    assert_eq!(
        m.version, 41,
        "the server version is only changed by a real sync"
    );
    assert_eq!(m.synced, 0);
    assert_ne!(m.date_modified, "2024-01-01 00:00:00");
    assert_eq!(
        item_fields(&dir, key),
        fm(&[("title", "ZN edited real title"), ("publisher", "Press")])
    );
}

#[test]
fn parity_note_attachment_annotation_stored_forms_and_edits() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let reader_dir = dir.clone();
    let (article, note, att, ann) = ("ART00001", "NOTE0001", "ATT00001", "ANN00001");
    let pdf = dir.join("zn test.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n%%EOF\n").unwrap();

    let note_data = json!({
        "itemType": "note", "parentItem": article,
        "note": "<p>Hello &amp; welcome note</p>", "tags": [{ "tag": "zn-note" }], "relations": {}
    });
    let att_data = json!({
        "itemType": "attachment", "parentItem": article, "linkMode": "imported_file",
        "title": "zn test.pdf", "contentType": "application/pdf", "tags": [], "relations": {}
    });
    let ann_data = json!({
        "parentItem": att, "type": "highlight", "color": "#ff6666", "sortIndex": "00000|000010|00020",
        "position": { "pageIndex": 0, "rects": [[1, 2, 3, 4.5]] },
        "text": "highlighted text", "comment": "a comment", "pageLabel": "7", "tags": [{ "name": "zn-ann" }]
    });
    // annotation first on purpose: the writer must order parents before children
    let mut att_write = wi(att, att_data);
    att_write.file = Some(ZoteroWriteFile {
        path: pdf.to_string_lossy().into_owned(),
        filename: "zn test.pdf".into(),
        content_type: "application/pdf".into(),
    });
    let results = apply_ok(
        &writer,
        vec![
            wa(ann, ann_data.clone()),
            att_write,
            wi(note, note_data.clone()),
            wi(
                article,
                json!({ "itemType": "journalArticle", "title": "Parent" }),
            ),
        ],
    );
    assert!(results.iter().all(|r| r.ok), "{results:?}");

    let stored = dir.join("storage").join(att).join("zn test.pdf");
    assert!(std::fs::read_to_string(&stored).unwrap().contains("%PDF"));
    let reported = results[1]
        .path
        .clone()
        .expect("the attachment result carries its stored path");
    assert!(std::fs::read_to_string(&reported).unwrap().contains("%PDF"));

    let (n_note, n_title): (String, String) = raw(&dir)
        .query_row(
            "SELECT n.note, n.title FROM itemNotes n JOIN items i ON i.itemID = n.itemID WHERE i.key = ?",
            [note],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        n_note,
        "<div class=\"zotero-note znv1\"><p>Hello &amp; welcome note</p></div>"
    );
    assert_eq!(n_title, "Hello & welcome note");

    let (link_mode, content_type, path, sync_state, hash): (i64, String, String, i64, Option<String>) = raw(&dir)
        .query_row(
            "SELECT a.linkMode, a.contentType, a.path, a.syncState, a.storageHash FROM itemAttachments a
             JOIN items i ON i.itemID = a.itemID WHERE i.key = ?",
            [att],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(
        (
            link_mode,
            content_type.as_str(),
            path.as_str(),
            sync_state,
            hash
        ),
        (0, "application/pdf", "storage:zn test.pdf", 0, None)
    );

    let (a_type, color, page_label, external, text, position): (i64, String, String, i64, String, String) = raw(&dir)
        .query_row(
            "SELECT a.type, a.color, a.pageLabel, a.isExternal, a.text, a.position FROM itemAnnotations a
             JOIN items i ON i.itemID = a.itemID WHERE i.key = ?",
            [ann],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .unwrap();
    assert_eq!(
        (a_type, color.as_str(), page_label.as_str(), external),
        (1, "#ff6666", "7", 0)
    );
    assert_eq!(text, "highlighted text");
    assert_eq!(position, "{\"pageIndex\":0,\"rects\":[[1,2,3,4.5]]}");

    let rn = reader_data(&reader_dir, EntityType::Item, note);
    assert_eq!(rn["itemType"], "note");
    assert_eq!(rn["parentItem"], article);
    assert!(
        rn["note"]
            .as_str()
            .unwrap()
            .contains("Hello &amp; welcome note")
    );
    let ra = reader_data(&reader_dir, EntityType::Item, att);
    assert_eq!(ra["linkMode"], "imported_file");
    assert_eq!(ra["contentType"], "application/pdf");
    assert_eq!(ra["filename"], "zn test.pdf");
    assert_eq!(ra["parentItem"], article);
    let rann = reader_data(&reader_dir, EntityType::Annotation, ann);
    assert_eq!(rann["type"], "highlight");
    assert_eq!(rann["parentItem"], att);
    assert_eq!(rann["pageLabel"], "7");
    assert_eq!(
        rann["position"],
        json!({ "pageIndex": 0, "rects": [[1, 2, 3, 4.5]] })
    );

    // edit the annotation and the note
    let mut edited_ann = ann_data;
    edited_ann["color"] = json!("#2ea8e5");
    edited_ann["comment"] = json!("edited");
    edited_ann["tags"] = json!([]);
    let mut edited_note = note_data;
    edited_note["note"] = json!("<p>Second line</p>");
    let r = apply_ok(&writer, vec![wa(ann, edited_ann), wi(note, edited_note)]);
    assert!(r.iter().all(|x| x.ok && x.changed == Some(true)));
    let rann = reader_data(&reader_dir, EntityType::Annotation, ann);
    assert_eq!(rann["color"], "#2ea8e5");
    assert_eq!(rann["comment"], "edited");
    assert_eq!(rann["tags"].as_array().map(Vec::len), Some(0));
    let title: String = raw(&dir)
        .query_row(
            "SELECT title FROM itemNotes WHERE itemID = (SELECT itemID FROM items WHERE key = ?)",
            [note],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(title, "Second line");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_annotation_on_non_pdf_parent_is_rejected_softly() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    apply_ok(
        &writer,
        vec![
            wi(
                "ART00001",
                json!({ "itemType": "journalArticle", "title": "A" }),
            ),
            wi(
                "ATTTXT01",
                json!({ "itemType": "attachment", "parentItem": "ART00001", "linkMode": "imported_file",
                        "title": "t.txt", "contentType": "text/plain", "filename": "t.txt" }),
            ),
        ],
    );
    let bad = json!({ "type": "note", "sortIndex": "00000|000000|00000", "position": { "pageIndex": 0 } });
    for parent in ["ART00001", "ATTTXT01"] {
        let mut data = bad.clone();
        data["parentItem"] = json!(parent);
        let r = apply_ok(&writer, vec![wa("ANNBAD01", data)]);
        assert!(!r[0].ok, "parent {parent}");
    }
    assert_eq!(
        count(&dir, "SELECT COUNT(*) FROM items WHERE key = ?", "ANNBAD01"),
        0
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_linked_file_keeps_path_and_linked_url_has_none() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let (article, lf, lu) = ("ART00001", "LINKFILE", "LINKURL1");
    let r = apply_ok(
        &writer,
        vec![
            wi(
                article,
                json!({ "itemType": "journalArticle", "title": "A" }),
            ),
            wi(
                lf,
                json!({ "itemType": "attachment", "parentItem": article, "linkMode": "linked_file",
                        "title": "Linked", "contentType": "application/pdf", "path": "C:\\somewhere\\x.pdf", "tags": [] }),
            ),
            wi(
                lu,
                json!({ "itemType": "attachment", "parentItem": article, "linkMode": "linked_url",
                        "title": "Web", "url": "https://example.org/", "contentType": "text/html", "tags": [] }),
            ),
        ],
    );
    assert!(r.iter().all(|x| x.ok), "{r:?}");
    let row = |key: &str| -> (Option<String>, i64) {
        raw(&dir)
            .query_row(
                "SELECT path, linkMode FROM itemAttachments WHERE itemID = (SELECT itemID FROM items WHERE key = ?)",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    };
    assert_eq!(row(lf), (Some("C:\\somewhere\\x.pdf".to_owned()), 2));
    assert_eq!(row(lu), (None, 3));
    let rf = reader_data(&dir, EntityType::Item, lf);
    assert_eq!(rf["linkMode"], "linked_file");
    assert_eq!(rf["path"], "C:\\somewhere\\x.pdf");
    let ru = reader_data(&dir, EntityType::Item, lu);
    assert_eq!(ru["linkMode"], "linked_url");
    assert_eq!(ru["url"], "https://example.org/");
    assert!(ru.get("path").is_none_or(Value::is_null));
    // erasing linked attachments touches no storage folder and succeeds
    let r = apply_ok(
        &writer,
        vec![
            wop(EntityType::Item, WriteOp::Erase, lf),
            wop(EntityType::Item, WriteOp::Erase, lu),
        ],
    );
    assert!(r.iter().all(|x| x.ok && x.changed == Some(true)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_trash_and_restore_items_and_collections() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let (ca, cb, article) = ("COLLAAAA", "COLLBBBB", "ART00001");
    apply_ok(
        &writer,
        vec![
            wc(ca, json!({ "name": "A" })),
            wc(cb, json!({ "name": "B", "parentCollection": ca })),
            wi(
                article,
                json!({ "itemType": "journalArticle", "title": "A" }),
            ),
        ],
    );
    let item_trashed = |d: &Path| {
        count(
            d,
            "SELECT COUNT(*) FROM deletedItems WHERE itemID = (SELECT itemID FROM items WHERE key = ?)",
            article,
        )
    };
    let colls_trashed = |d: &Path| -> i64 {
        raw(d)
            .query_row(
                "SELECT COUNT(*) FROM deletedCollections d JOIN collections c ON c.collectionID = d.collectionID
                 WHERE c.key IN ('COLLAAAA', 'COLLBBBB')",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };

    apply_ok(
        &writer,
        vec![
            wop(EntityType::Item, WriteOp::Trash, article),
            wop(EntityType::Collection, WriteOp::Trash, ca),
        ],
    );
    assert_eq!(item_trashed(&dir), 1);
    assert_eq!(
        colls_trashed(&dir),
        2,
        "trashing a collection trashes its sub-collection"
    );
    let truthy = |v: Option<&Value>| v.is_some_and(|v| v == &json!(1) || v == &json!(true));
    assert!(truthy(
        reader_data(&dir, EntityType::Item, article).get("deleted")
    ));
    assert!(truthy(
        reader_data(&dir, EntityType::Collection, ca).get("deleted")
    ));
    let again = apply_ok(
        &writer,
        vec![wop(EntityType::Item, WriteOp::Trash, article)],
    );
    assert!(again[0].ok);
    assert_eq!(again[0].changed, Some(false));

    apply_ok(
        &writer,
        vec![
            wop(EntityType::Item, WriteOp::Restore, article),
            wop(EntityType::Collection, WriteOp::Restore, ca),
        ],
    );
    assert_eq!(item_trashed(&dir), 0);
    assert_eq!(
        colls_trashed(&dir),
        1,
        "the sub-collection stays in the trash"
    );
    apply_ok(
        &writer,
        vec![wop(EntityType::Collection, WriteOp::Restore, cb)],
    );
    assert_eq!(colls_trashed(&dir), 0);
    assert!(
        reader_data(&dir, EntityType::Item, article)
            .get("deleted")
            .is_none()
    );

    // trashing something that does not exist is a soft failure
    let missing = apply_ok(
        &writer,
        vec![wop(EntityType::Item, WriteOp::Trash, "MISSING1")],
    );
    assert!(!missing[0].ok);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_in_publications_writes_and_clears_the_row() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let key = "ART00001";
    let base = json!({ "itemType": "journalArticle", "title": "Mine" });
    apply_ok(&writer, vec![wi(key, base.clone())]);
    let rows = |d: &Path| {
        count(
            d,
            "SELECT COUNT(*) FROM publicationsItems WHERE itemID = (SELECT itemID FROM items WHERE key = ?)",
            key,
        )
    };
    assert_eq!(rows(&dir), 0);

    let mut on = base.clone();
    on["inPublications"] = json!(true);
    let r = apply_ok(&writer, vec![wi(key, on)]);
    assert_eq!(r[0].changed, Some(true));
    assert_eq!(rows(&dir), 1);
    assert_eq!(
        reader_data(&dir, EntityType::Item, key)["inPublications"],
        true
    );

    let r = apply_ok(&writer, vec![wi(key, base)]);
    assert_eq!(r[0].changed, Some(true));
    assert_eq!(rows(&dir), 0);
    assert!(
        reader_data(&dir, EntityType::Item, key)
            .get("inPublications")
            .is_none()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_erase_removes_children_logs_deletes_and_storage_folder() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let (ca, cb) = ("COLLAAAA", "COLLBBBB");
    let (article, note, att, ann) = ("ART00001", "NOTE0001", "ATT00001", "ANN00001");
    let pdf = dir.join("src.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n%%EOF\n").unwrap();
    let mut att_write = wi(
        att,
        json!({ "itemType": "attachment", "parentItem": article, "linkMode": "imported_file",
                "title": "src.pdf", "contentType": "application/pdf" }),
    );
    att_write.file = Some(ZoteroWriteFile {
        path: pdf.to_string_lossy().into_owned(),
        filename: "src.pdf".into(),
        content_type: "application/pdf".into(),
    });
    let r = apply_ok(
        &writer,
        vec![
            wc(ca, json!({ "name": "A" })),
            wc(cb, json!({ "name": "B", "parentCollection": ca })),
            wi(
                article,
                json!({ "itemType": "journalArticle", "title": "T", "collections": [ca, cb],
                                "tags": [{ "tag": "only-here" }],
                                "creators": [{ "creatorType": "author", "firstName": "Only", "lastName": "Here" }] }),
            ),
            wi(
                note,
                json!({ "itemType": "note", "parentItem": article, "note": "<p>n</p>" }),
            ),
            att_write,
            wa(
                ann,
                json!({ "parentItem": att, "type": "highlight", "sortIndex": "00000|000001|00000",
                            "position": { "pageIndex": 0, "rects": [[0, 0, 1, 1]] } }),
            ),
        ],
    );
    assert!(r.iter().all(|x| x.ok), "{r:?}");
    assert!(dir.join("storage").join(att).exists());

    let r = apply_ok(
        &writer,
        vec![
            wop(EntityType::Item, WriteOp::Erase, article),
            wop(EntityType::Collection, WriteOp::Erase, ca),
        ],
    );
    assert!(r.iter().all(|x| x.ok && x.changed == Some(true)));
    for k in [article, note, att, ann] {
        assert_eq!(
            count(&dir, "SELECT COUNT(*) FROM items WHERE key = ?", k),
            0,
            "{k}"
        );
    }
    assert_eq!(
        count0(
            &dir,
            "SELECT COUNT(*) FROM collections WHERE key IN ('COLLAAAA', 'COLLBBBB')"
        ),
        0
    );
    assert_eq!(
        count0(
            &dir,
            "SELECT COUNT(*) FROM itemAnnotations WHERE parentItemID NOT IN (SELECT itemID FROM items)"
        ),
        0
    );
    // orphan tag and creator went with the item
    assert_eq!(
        count0(&dir, "SELECT COUNT(*) FROM tags WHERE name = 'only-here'"),
        0
    );
    assert_eq!(
        count0(
            &dir,
            "SELECT COUNT(*) FROM creators WHERE lastName = 'Here'"
        ),
        0
    );
    // syncDeleteLog: 3 = item (annotations too), 1 = collection
    let log: Vec<String> = {
        let conn = raw(&dir);
        let mut st = conn
            .prepare("SELECT syncObjectTypeID, key FROM syncDeleteLog")
            .unwrap();
        st.query_map([], |r| {
            Ok(format!(
                "{}:{}",
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?
            ))
        })
        .unwrap()
        .map(|x| x.unwrap())
        .collect()
    };
    for k in [article, note, att, ann] {
        assert!(log.contains(&format!("3:{k}")), "{k} in {log:?}");
    }
    for k in [ca, cb] {
        assert!(log.contains(&format!("1:{k}")), "{k} in {log:?}");
    }
    assert!(!dir.join("storage").join(att).exists());

    let reader = ZoteroDbReader::new(opts(&dir));
    let known = KnownKeys {
        item: [article, note, att]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        collection: [ca, cb].into_iter().map(str::to_owned).collect(),
        annotation: [ann].into_iter().map(str::to_owned).collect(),
        ..Default::default()
    };
    // Like the TS test, ask "since" a point before the erase: the delete log is only read with a `since`.
    let since = Some("2000-01-01T00:00:00Z");
    let ch = reader
        .changes_since_with_known(since, Some(&known))
        .unwrap();
    for (ty, k) in [
        (EntityType::Item, article),
        (EntityType::Item, note),
        (EntityType::Item, att),
        (EntityType::Annotation, ann),
        (EntityType::Collection, ca),
        (EntityType::Collection, cb),
    ] {
        assert!(
            ch.deletes.iter().any(|d| d.entity_type == ty && d.key == k),
            "{k}"
        );
    }
    // without known keys the delete log still reports every key
    let ch2 = reader.changes_since(since).unwrap();
    for k in [article, note, att, ann, ca, cb] {
        assert!(ch2.deletes.iter().any(|d| d.key == k), "{k}");
    }
    // erasing something already gone is a no-op
    let r = apply_ok(
        &writer,
        vec![wop(EntityType::Item, WriteOp::Erase, article)],
    );
    assert!(r[0].ok);
    assert_eq!(r[0].changed, Some(false));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_backups_are_pruned_and_database_passes_integrity_checks() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir)); // keep_backups: Some(2)
    for i in 0..4 {
        apply_ok(
            &writer,
            vec![wc(
                &format!("COLL000{i}"),
                json!({ "name": format!("c{i}") }),
            )],
        );
    }
    let backups = std::fs::read_dir(dir.join("zotero-next-backups"))
        .unwrap()
        .count();
    // the two newest and the first of the day
    assert_eq!(backups, 3);
    let conn = raw(&dir);
    let quick: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(quick, "ok");
    let fk_rows = conn
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .query_map([], |_| Ok(()))
        .unwrap()
        .count();
    assert_eq!(fk_rows, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_lock_held_by_another_connection_makes_apply_report_locked() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let other =
        Connection::open_with_flags(dir.join("zotero.sqlite"), OpenFlags::SQLITE_OPEN_READ_WRITE)
            .unwrap();
    other.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert!(!writer.can_write().unwrap());
    let err = writer
        .apply(&[wc("LOCKED01", json!({ "name": "nope" }))])
        .unwrap_err();
    assert!(is_zotero_locked_error(&err));
    other.execute_batch("ROLLBACK").unwrap();
    drop(other);
    assert!(writer.can_write().unwrap());
    assert_eq!(
        count(
            &dir,
            "SELECT COUNT(*) FROM collections WHERE key = ?",
            "LOCKED01"
        ),
        0
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_unexpected_database_error_rolls_the_whole_batch_back() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    raw(&dir)
        .execute_batch(
            "CREATE TRIGGER zn_boom BEFORE INSERT ON tags WHEN NEW.name = 'zn-boom' BEGIN SELECT RAISE(ABORT, 'boom'); END",
        )
        .unwrap();
    let before: i64 = raw(&dir)
        .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .unwrap();
    let res = writer.apply(&[
        wi(
            "BOOKOK01",
            json!({ "itemType": "book", "title": "rolled back", "tags": [], "collections": [] }),
        ),
        wi(
            "BOOKBOOM",
            json!({ "itemType": "book", "title": "boom", "tags": [{ "tag": "zn-boom" }] }),
        ),
    ]);
    assert!(res.is_err());
    let after: i64 = raw(&dir)
        .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(after, before, "the first, valid write was rolled back too");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- itemType changes (core/test/zotero-db/itemtype.test.ts) ----

#[test]
fn parity_itemtype_blogpost_to_webpage_remaps_fields_keeps_version_and_is_idempotent() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let key = "PUX4PUM5";
    let creators = json!([
        { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
        { "creatorType": "commenter", "firstName": "Grace", "lastName": "Hopper" }
    ]);
    apply_ok(
        &writer,
        vec![wi(
            key,
            json!({
                "itemType": "blogPost", "title": "Understanding SQLite Triggers",
                "blogTitle": "Systems Engineering Blog", "websiteType": "Technical Blog", "ISSN": "1234-5678",
                "date": "2026-01-15", "url": "https://example.org/sqlite-triggers",
                "creators": creators, "tags": [{ "tag": "sqlite" }]
            }),
        )],
    );
    set_synced_version(&dir, key, 7, "2026-01-15 10:00:00");
    let before = item_meta(&dir, key);
    assert_eq!(
        (before.type_name.as_str(), before.version, before.synced),
        ("blogPost", 7, 1)
    );
    let f = item_fields(&dir, key);
    assert_eq!(f["blogTitle"], "Systems Engineering Blog");
    assert_eq!(f["ISSN"], "1234-5678");

    let r = apply_ok(
        &writer,
        vec![wi(
            key,
            json!({
                "itemType": "webpage", "title": "Understanding SQLite Triggers",
                "blogTitle": "Systems Engineering Blog", "websiteType": "Technical Blog",
                "date": "2026-01-15", "url": "https://example.org/sqlite-triggers",
                "creators": creators, "tags": [{ "tag": "sqlite" }]
            }),
        )],
    );
    assert!(r[0].ok);
    assert_eq!(r[0].changed, Some(true));
    let after = item_meta(&dir, key);
    assert_eq!(after.type_name, "webpage");
    assert_eq!(after.version, 7);
    assert_eq!(after.synced, 0);
    assert!(after.client_version > before.client_version);

    let f = item_fields(&dir, key);
    assert_eq!(f["websiteTitle"], "Systems Engineering Blog");
    assert_eq!(f["websiteType"], "Technical Blog");
    assert!(!f.contains_key("blogTitle"));
    assert!(!f.contains_key("ISSN"));
    assert!(!f.contains_key("extra"));
    // commenter is not valid on webpage: it becomes the primary type (author)
    assert_eq!(
        item_creators(&dir, key),
        vec![
            (
                "author".to_owned(),
                "Ada".to_owned(),
                "Lovelace".to_owned(),
                0
            ),
            (
                "author".to_owned(),
                "Grace".to_owned(),
                "Hopper".to_owned(),
                0
            ),
        ]
    );
    let back = reader_data(&dir, EntityType::Item, key);
    assert_eq!(back["itemType"], "webpage");
    assert_eq!(back["websiteTitle"], "Systems Engineering Blog");
    assert_eq!(back["date"], "2026-01-15");
    assert!(back.get("blogTitle").is_none());
    assert!(back.get("ISSN").is_none());

    // re-applying the webpage payload (already remapped) is a no-op
    let cv = item_meta(&dir, key).client_version;
    let noop = apply_ok(
        &writer,
        vec![wi(
            key,
            json!({
                "itemType": "webpage", "title": "Understanding SQLite Triggers",
                "websiteTitle": "Systems Engineering Blog", "websiteType": "Technical Blog",
                "date": "2026-01-15", "url": "https://example.org/sqlite-triggers",
                "creators": [
                    { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
                    { "creatorType": "author", "firstName": "Grace", "lastName": "Hopper" }
                ],
                "tags": [{ "tag": "sqlite" }]
            }),
        )],
    );
    assert!(noop[0].ok);
    assert_eq!(noop[0].changed, Some(false));
    assert_eq!(item_meta(&dir, key).client_version, cv);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_itemtype_direct_website_title_wins_over_blog_title_in_any_key_order() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let (direct, blog_first, site_first) = ("DIRECT01", "BLOGFRST", "SITEFRST");
    for k in [direct, blog_first, site_first] {
        apply_ok(
            &writer,
            vec![wi(
                k,
                json!({ "itemType": "blogPost", "title": "Post", "blogTitle": "Original Blog" }),
            )],
        );
    }
    let cases = [
        (
            direct,
            json!({ "itemType": "webpage", "title": "Post", "websiteTitle": "Converted Site" }),
            "Converted Site",
        ),
        (
            blog_first,
            json!({ "itemType": "webpage", "title": "Post", "blogTitle": "Stale Blog", "websiteTitle": "Explicit Site" }),
            "Explicit Site",
        ),
        (
            site_first,
            json!({ "itemType": "webpage", "title": "Post", "websiteTitle": "Explicit Site", "blogTitle": "Stale Blog" }),
            "Explicit Site",
        ),
    ];
    for (key, data, site) in cases {
        let r = apply_ok(&writer, vec![wi(key, data)]);
        assert!(r[0].ok, "{key}");
        assert_eq!(r[0].changed, Some(true), "{key}");
        assert_eq!(
            item_fields(&dir, key),
            fm(&[("title", "Post"), ("websiteTitle", site)]),
            "{key}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_itemtype_journal_article_to_book_moves_unmapped_fields_to_extra() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let key = "DEEPTHOU";
    let body = |item_type: &str| {
        json!({
            "itemType": item_type, "title": "Deep Thoughts", "publicationTitle": "Journal of Thought",
            "journalAbbreviation": "J. Thought", "issue": "4", "volume": "12", "DOI": "10.1234/thought.1",
            "extra": "PMID: 98765",
            "creators": [
                { "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" },
                { "creatorType": "reviewedAuthor", "firstName": "Alan", "lastName": "Turing" },
                { "creatorType": "editor", "firstName": "Grace", "lastName": "Hopper" }
            ]
        })
    };
    apply_ok(&writer, vec![wi(key, body("journalArticle"))]);
    let r = apply_ok(&writer, vec![wi(key, body("book"))]);
    assert!(r[0].ok);
    assert_eq!(r[0].changed, Some(true));
    assert_eq!(item_meta(&dir, key).type_name, "book");
    assert_eq!(
        item_fields(&dir, key),
        fm(&[
            ("title", "Deep Thoughts"),
            ("volume", "12"),
            ("DOI", "10.1234/thought.1"),
            (
                "extra",
                "PMID: 98765\npublicationTitle: Journal of Thought\njournalAbbreviation: J. Thought\nissue: 4"
            ),
        ])
    );
    // reviewedAuthor is not valid on book: it becomes author, editor stays editor
    let kinds: Vec<(String, String)> = item_creators(&dir, key)
        .into_iter()
        .map(|c| (c.0, c.2))
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("author".to_owned(), "Lovelace".to_owned()),
            ("author".to_owned(), "Turing".to_owned()),
            ("editor".to_owned(), "Hopper".to_owned()),
        ]
    );

    // dropping a creator whose old type is invalid on the new type purges the orphan creator row
    let orphan = "ORPHAN01";
    apply_ok(
        &writer,
        vec![wi(
            orphan,
            json!({ "itemType": "journalArticle", "title": "Orphan Creator Test",
                    "creators": [{ "creatorType": "reviewedAuthor", "firstName": "Unique", "lastName": "Reviewer" }] }),
        )],
    );
    let r = apply_ok(
        &writer,
        vec![wi(
            orphan,
            json!({ "itemType": "book", "title": "Orphan Creator Test", "creators": [] }),
        )],
    );
    assert!(r[0].ok);
    assert_eq!(r[0].changed, Some(true));
    assert!(item_creators(&dir, orphan).is_empty());
    assert_eq!(
        count0(
            &dir,
            "SELECT COUNT(*) FROM creators WHERE lastName = 'Reviewer'"
        ),
        0
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_itemtype_journal_article_and_preprint_swap_publisher_and_repository() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let key = "PREPRINT";
    apply_ok(
        &writer,
        vec![wi(
            key,
            json!({ "itemType": "journalArticle", "title": "Preprint Paper", "publisher": "bioRxiv",
                    "publicationTitle": "Working Papers", "DOI": "10.1101/2026.01.01" }),
        )],
    );
    let r = apply_ok(
        &writer,
        vec![wi(
            key,
            json!({ "itemType": "preprint", "title": "Preprint Paper", "publisher": "bioRxiv",
                    "publicationTitle": "Working Papers", "DOI": "10.1101/2026.01.01" }),
        )],
    );
    assert_eq!(r[0].changed, Some(true));
    assert_eq!(item_meta(&dir, key).type_name, "preprint");
    assert_eq!(
        item_fields(&dir, key),
        fm(&[
            ("title", "Preprint Paper"),
            ("repository", "bioRxiv"),
            ("DOI", "10.1101/2026.01.01"),
            ("extra", "publicationTitle: Working Papers"),
        ])
    );
    let r = apply_ok(
        &writer,
        vec![wi(
            key,
            json!({ "itemType": "journalArticle", "title": "Preprint Paper", "repository": "bioRxiv",
                    "DOI": "10.1101/2026.01.01" }),
        )],
    );
    assert_eq!(r[0].changed, Some(true));
    assert_eq!(item_meta(&dir, key).type_name, "journalArticle");
    assert_eq!(
        item_fields(&dir, key),
        fm(&[
            ("title", "Preprint Paper"),
            ("publisher", "bioRxiv"),
            ("DOI", "10.1101/2026.01.01")
        ])
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_itemtype_change_with_identical_fields_still_marks_changed() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let key = "MINIMAL1";
    let shared = |item_type: &str| {
        json!({
            "itemType": item_type, "title": "Minimal Page", "url": "https://example.org/minimal",
            "date": "2025-11-20",
            "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Doe" }],
            "tags": [{ "tag": "web" }]
        })
    };
    apply_ok(&writer, vec![wi(key, shared("blogPost"))]);
    set_synced_version(&dir, key, 3, "2025-11-20 12:00:00");
    let before = item_meta(&dir, key);
    assert_eq!(
        (before.type_name.as_str(), before.version, before.synced),
        ("blogPost", 3, 1)
    );

    let r = apply_ok(&writer, vec![wi(key, shared("webpage"))]);
    assert!(r[0].ok);
    assert_eq!(r[0].changed, Some(true));
    let after = item_meta(&dir, key);
    assert_eq!(after.type_name, "webpage");
    assert_eq!(after.version, 3);
    assert_eq!(after.synced, 0);
    assert_eq!(after.client_version, before.client_version + 1);
    assert_ne!(after.date_modified, "2025-11-20 12:00:00");
    assert_ne!(after.client_date_modified, "2025-11-20 12:00:00");
    assert_eq!(
        item_fields(&dir, key),
        fm(&[
            ("title", "Minimal Page"),
            ("url", "https://example.org/minimal"),
            ("date", "2025-11-20 2025-11-20"),
        ])
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_itemtype_structural_changes_are_rejected_with_exact_messages() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));
    let (web, note, att, ann) = ("WEBPAGE1", "NOTEONE1", "ATTONE01", "ANNONE01");
    let setup = apply_ok(
        &writer,
        vec![
            wi(web, json!({ "itemType": "webpage", "title": "A page" })),
            wi(note, json!({ "itemType": "note", "note": "<p>A note</p>" })),
            wi(
                att,
                json!({ "itemType": "attachment", "parentItem": web, "linkMode": "imported_file", "title": "doc.pdf",
                        "contentType": "application/pdf", "filename": "doc.pdf" }),
            ),
            wa(
                ann,
                json!({ "parentItem": att, "type": "highlight", "sortIndex": "00000|000001|00000",
                        "position": { "pageIndex": 0, "rects": [[0, 0, 1, 1]] } }),
            ),
        ],
    );
    assert!(setup.iter().all(|r| r.ok), "{setup:?}");

    let cases: [(&str, &str, &str, String); 8] = [
        (
            note,
            "note",
            "webpage",
            "changing itemType (note -> webpage) is not supported".into(),
        ),
        (
            web,
            "webpage",
            "note",
            "changing itemType (webpage -> note) is not supported".into(),
        ),
        (
            att,
            "attachment",
            "webpage",
            "changing itemType (attachment -> webpage) is not supported".into(),
        ),
        (
            web,
            "webpage",
            "attachment",
            "changing itemType (webpage -> attachment) is not supported".into(),
        ),
        (
            note,
            "note",
            "attachment",
            "changing itemType (note -> attachment) is not supported".into(),
        ),
        (
            att,
            "attachment",
            "note",
            "changing itemType (attachment -> note) is not supported".into(),
        ),
        (
            web,
            "webpage",
            "annotation",
            "annotations must use type 'annotation'".into(),
        ),
        (
            ann,
            "annotation",
            "webpage",
            format!("{ann} is an annotation, not an item"),
        ),
    ];
    for (key, from_type, to_type, expected) in cases {
        let mut payload = json!({ "itemType": to_type, "title": "Attempted change" });
        if to_type == "note" {
            payload["note"] = json!("<p>nope</p>");
        }
        if to_type == "attachment" {
            payload["linkMode"] = json!("linked_url");
        }
        let r = apply_ok(&writer, vec![wi(key, payload)]);
        assert!(!r[0].ok, "{from_type} -> {to_type}");
        assert_eq!(
            r[0].error.as_deref(),
            Some(expected.as_str()),
            "{from_type} -> {to_type}"
        );
        assert_eq!(item_meta(&dir, key).type_name, from_type);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_attachment_erase_removes_storage_folder_only_after_commit() {
    let make = || {
        let dir = create_minimal_zotero_dir();
        let writer = ZoteroDbWriter::new(opts(&dir));
        apply_ok(
            &writer,
            vec![wi(
                "ATTERASE",
                json!({ "itemType": "attachment", "linkMode": "imported_file", "title": "p.pdf",
                        "filename": "p.pdf", "contentType": "application/pdf" }),
            )],
        );
        let folder = dir.join("storage").join("ATTERASE");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("p.pdf"), b"%PDF-1.4 synthetic").unwrap();
        (dir, writer, folder)
    };

    // committed erase: the folder goes
    let (dir, writer, folder) = make();
    let r = apply_ok(
        &writer,
        vec![wop(EntityType::Item, WriteOp::Erase, "ATTERASE")],
    );
    assert!(r[0].ok);
    assert_eq!(
        count(&dir, "SELECT COUNT(*) FROM items WHERE key = ?", "ATTERASE"),
        0
    );
    assert!(!folder.exists());
    let _ = std::fs::remove_dir_all(&dir);

    // the write fails after the erase queued the folder removal: row and files must both survive
    let (dir, writer, folder) = make();
    raw(&dir)
        .execute_batch(
            "CREATE TRIGGER zn_refuse_log BEFORE INSERT ON syncDeleteLog BEGIN SELECT RAISE(ABORT, 'refused after the erase'); END",
        )
        .unwrap();
    assert!(
        writer
            .apply(&[wop(EntityType::Item, WriteOp::Erase, "ATTERASE")])
            .is_err()
    );
    assert_eq!(
        count(&dir, "SELECT COUNT(*) FROM items WHERE key = ?", "ATTERASE"),
        1
    );
    assert!(folder.join("p.pdf").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parity_end_to_end_sync_push_after_zinc_itemtype_change_blogpost_to_webpage() {
    use crate::sync::api::{SyncOptions, SyncService};
    use zn_db::db::items::patch_item_value;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;

    let dir = create_minimal_zotero_dir();
    let zotero_writer = ZoteroDbWriter::new(opts(&dir));
    let key = "PUX4PUM5";
    apply_ok(
        &zotero_writer,
        vec![wi(
            key,
            json!({
                "itemType": "blogPost", "title": "Synced Post", "blogTitle": "Example Blog",
                "url": "https://example.org/post",
                "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }]
            }),
        )],
    );

    let zinc = RusqliteBackend::open_library(":memory:").unwrap();
    let svc = SyncService::new(
        &zinc,
        SyncOptions {
            poll_ms: 0,
            watch: false,
            own_storage_dir: Some(None),
            ..SyncOptions::new(dir.to_string_lossy().into_owned())
        },
        Box::new(ZoteroDbReader::new(opts(&dir))),
        Box::new(ZoteroDbWriter::new(opts(&dir))),
        Some(Box::new(no_running)),
        Some(Box::new(NativeFs)),
        None,
    );
    svc.pull(&zinc).unwrap();
    svc.set_enabled(&zinc, true).unwrap();

    // change the item type in Zinc, the same call the item pane makes
    let patched = patch_item_value(&zinc, key, &json!({ "itemType": "webpage" })).unwrap();
    assert_eq!(patched.data["itemType"], "webpage");
    assert_eq!(patched.data["websiteTitle"], "Example Blog");
    assert!(patched.data.get("blogTitle").is_none());

    // push into the Zotero database and check it completed cleanly
    svc.push(&zinc).unwrap();
    let st = svc.status(&zinc).unwrap();
    assert_eq!(st.pending, 0);
    assert_eq!(st.last_error, None);
    assert_eq!(item_meta(&dir, key).type_name, "webpage");
    let fields = item_fields(&dir, key);
    assert_eq!(fields["title"], "Synced Post");
    assert_eq!(fields["websiteTitle"], "Example Blog");
    assert!(!fields.contains_key("blogTitle"));

    // a later pull neither conflicts nor reverts the change
    svc.pull(&zinc).unwrap();
    assert_eq!(svc.status(&zinc).unwrap().conflicts, 0);
    let rows = zinc
        .query_rows(
            "SELECT item_type FROM items WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap();
    assert_eq!(rows[0].get_str("item_type"), Some("webpage"));
    let _ = std::fs::remove_dir_all(&dir);
}

// Annotations between a real Zotero database (made here) and a Zinc library, through the sync service.

/// A Zotero library with a PDF and one annotation on it, and a Zinc library that reads it.
struct Pair {
    dir: PathBuf,
    db: zn_db::db::rusqlite_backend::RusqliteBackend,
    svc: crate::sync::api::SyncService,
}

impl Drop for Pair {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Pair {
    fn new(tags: Value) -> Self {
        let dir = create_minimal_zotero_dir();
        let pdf = dir.join("paper.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\n%%EOF\n").unwrap();
        let mut file = wi("ATT00001", json!({
            "itemType": "attachment", "linkMode": "imported_file", "title": "paper.pdf", "contentType": "application/pdf"
        }));
        file.file = Some(ZoteroWriteFile {
            path: pdf.to_string_lossy().into_owned(),
            filename: "paper.pdf".into(),
            content_type: "application/pdf".into(),
        });
        let mark = wa("ANN00001", json!({
            "parentItem": "ATT00001", "type": "highlight", "color": "#ffd400", "text": "quoted", "comment": "first",
            "sortIndex": "00000|000010|00020", "position": { "pageIndex": 0, "rects": [[1, 2, 3, 4]] }, "tags": tags
        }));
        assert!(apply_ok(&ZoteroDbWriter::new(opts(&dir)), vec![file, mark]).iter().all(|r| r.ok));
        // What Zotero has was there for a while.
        raw(&dir)
            .execute_batch("UPDATE items SET synced = 1, dateModified = '2026-01-01 00:00:00', clientDateModified = '2026-01-01 00:00:00'")
            .unwrap();
        let db = zn_db::db::rusqlite_backend::RusqliteBackend::open_library(":memory:").unwrap();
        let svc = crate::sync::api::SyncService::new(
            &db,
            crate::sync::api::SyncOptions::new(dir.to_string_lossy().into_owned()),
            Box::new(ZoteroDbReader::new(opts(&dir))),
            Box::new(ZoteroDbWriter::new(opts(&dir))),
            Some(Box::new(|| false)),
            None,
            None,
        );
        Self { dir, db, svc }
    }

    fn external(tags: Value) -> Self {
        let pair = Self::new(tags);
        raw(&pair.dir).execute_batch("UPDATE itemAnnotations SET isExternal = 1").unwrap();
        pair
    }

    fn read(&self) {
        self.svc.pull(&self.db).unwrap();
        assert_eq!(self.svc.status(&self.db).unwrap().last_error, None);
    }

    /// Reads, then writes, as the app does.
    fn sync(&self) {
        self.svc.set_enabled(&self.db, true).unwrap();
        self.svc.sync_now(&self.db).unwrap();
        assert_eq!(self.svc.status(&self.db).unwrap().last_error, None);
    }

    fn here(&self) -> Value {
        let rows = self.db.query_rows("SELECT data FROM annotations WHERE key = 'ANN00001'", &[]).unwrap();
        serde_json::from_str(rows[0].get_str("data").unwrap()).unwrap()
    }

    fn edit(&self, field: &str, value: &str) {
        self.db
            .execute(
                "UPDATE annotations SET data = json_set(data, '$.' || ?, json(?)), date_modified = '2026-06-01T00:00:00Z'",
                &[SqlValue::Text(field.to_owned()), SqlValue::Text(value.to_owned())],
            )
            .unwrap();
    }

    fn waiting(&self, queue: &str) -> i64 {
        let rows = self.db.query_rows(&format!("SELECT count(*) AS n FROM {queue} WHERE type = 'annotation'"), &[]);
        rows.unwrap()[0].get_i64("n").unwrap()
    }

    fn tags_in_zotero(&self) -> Vec<(String, i64)> {
        let conn = raw(&self.dir);
        let mut found = conn
            .prepare("SELECT t.name, i.type FROM itemTags i JOIN tags t USING (tagID) ORDER BY t.name")
            .unwrap();
        found.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    fn mark_in_zotero(&self) -> (String, i64) {
        raw(&self.dir)
            .query_row("SELECT comment, isExternal FROM itemAnnotations", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
    }
}

#[test]
fn an_automatic_tag_of_an_annotation_stays_automatic_in_zotero() {
    let pair = Pair::new(json!([{ "name": "auto", "type": 1 }, { "name": "mine" }]));
    pair.read();
    assert_eq!(pair.here()["tags"], json!([{ "name": "auto", "type": 1 }, { "name": "mine" }]));
    pair.edit("comment", "\"second\"");
    pair.sync();
    assert_eq!(pair.mark_in_zotero(), ("second".into(), 0));
    assert_eq!(pair.tags_in_zotero(), [("auto".into(), 1), ("mine".into(), 0)]);
}

/// Zinc 0.10.3 did not store that a tag is automatic.
#[test]
fn an_old_row_without_the_kind_of_its_tags_does_not_change_them_in_zotero() {
    let pair = Pair::new(json!([{ "name": "auto", "type": 1 }, { "name": "mine" }]));
    pair.read();
    pair.db.execute_batch("INSERT INTO sync_flags(name) VALUES('suppress'), ('suppress_zotero')").unwrap();
    pair.edit("tags", r#"[{"name":"auto"},{"name":"mine"}]"#);
    pair.db.execute_batch("DELETE FROM sync_flags").unwrap();
    pair.edit("comment", "\"second\"");
    pair.sync();
    assert_eq!(pair.mark_in_zotero(), ("second".into(), 0));
    assert_eq!(pair.tags_in_zotero(), [("auto".into(), 1), ("mine".into(), 0)]);
}

#[test]
fn an_annotation_of_the_pdf_stays_one_in_zotero() {
    let pair = Pair::external(json!([]));
    pair.read();
    assert_eq!(pair.here()["isExternal"], true);
    assert_eq!(pair.waiting("sync_outbox"), 0, "it is not for zotero.org");

    // Only removed pages move it.
    pair.edit("position", r#"{"pageIndex":3,"rects":[[1,2,3,4]]}"#);
    pair.sync();
    assert_eq!(pair.mark_in_zotero(), ("first".into(), 1));
    let position: String = raw(&pair.dir).query_row("SELECT position FROM itemAnnotations", [], |r| r.get(0)).unwrap();
    assert!(position.contains("\"pageIndex\":3"), "{position}");
}

/// Zinc 0.10.3 stored these without the mark, and let people edit them.
#[test]
fn an_annotation_of_the_pdf_stored_by_an_older_version_is_put_right() {
    let pair = Pair::external(json!([]));
    pair.read();
    pair.db.execute_batch("UPDATE annotations SET data = json_remove(data, '$.isExternal');
        DELETE FROM sync_state WHERE name = 'zotero_external_read'").unwrap();
    pair.edit("comment", "\"changed in Zinc\"");

    pair.sync();

    assert_eq!(pair.mark_in_zotero(), ("first".into(), 1), "the original is as it was");
    assert_eq!((&pair.here()["isExternal"], &pair.here()["comment"]), (&json!(true), &json!("first")));
    assert_eq!((pair.waiting("zotero_outbox"), pair.waiting("sync_outbox")), (0, 0));
}

#[test]
fn all_schema_date_fields_round_trip_as_multipart_and_access_date_stays_timestamp() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));

    let book = json!({
        "itemType": "book",
        "title": "Reprint Monograph",
        "date": "2024",
        "originalDate": "May 17, 1859",
        "accessDate": "2024-04-16T12:34:56Z"
    });
    let case_item = json!({
        "itemType": "case",
        "caseName": "R v Example",
        "dateDecided": "May 17, 2016"
    });
    let statute = json!({
        "itemType": "statute",
        "nameOfAct": "Sample Act",
        "dateEnacted": "1998-07-01"
    });
    let patent = json!({
        "itemType": "patent",
        "title": "Optical Sensor",
        "filingDate": "2019-01-10",
        "issueDate": "June 15, 2021",
        "priorityDate": "May 1, 2018",
        "accessDate": "2024-05-01T08:00:00Z"
    });

    let res = apply_ok(
        &writer,
        vec![
            wi("BOOK0001", book.clone()),
            wi("CASE0001", case_item.clone()),
            wi("STAT0001", statute.clone()),
            wi("PATN0001", patent.clone()),
        ],
    );
    assert!(res.iter().all(|r| r.ok && r.changed == Some(true)));

    assert_eq!(item_fields(&dir, "BOOK0001")["date"], "2024-00-00 2024");
    assert_eq!(
        item_fields(&dir, "BOOK0001")["originalDate"],
        "1859-05-17 May 17, 1859"
    );
    assert_eq!(
        item_fields(&dir, "BOOK0001")["accessDate"],
        "2024-04-16 12:34:56"
    );
    assert_eq!(
        item_fields(&dir, "CASE0001")["dateDecided"],
        "2016-05-17 May 17, 2016"
    );
    assert_eq!(
        item_fields(&dir, "STAT0001")["dateEnacted"],
        "1998-07-01 1998-07-01"
    );
    assert_eq!(
        item_fields(&dir, "PATN0001")["filingDate"],
        "2019-01-10 2019-01-10"
    );
    assert_eq!(
        item_fields(&dir, "PATN0001")["issueDate"],
        "2021-06-15 June 15, 2021"
    );
    assert_eq!(
        item_fields(&dir, "PATN0001")["priorityDate"],
        "2018-05-01 May 1, 2018"
    );
    assert_eq!(
        item_fields(&dir, "PATN0001")["accessDate"],
        "2024-05-01 08:00:00"
    );

    // Reader returns plain display text for every date field and leaves accessDate intact.
    let read_book = reader_data(&dir, EntityType::Item, "BOOK0001");
    assert_eq!(read_book["date"], "2024");
    assert_eq!(read_book["originalDate"], "May 17, 1859");
    assert_eq!(read_book["accessDate"], "2024-04-16 12:34:56");
    assert_eq!(
        reader_data(&dir, EntityType::Item, "CASE0001")["dateDecided"],
        "May 17, 2016"
    );
    assert_eq!(
        reader_data(&dir, EntityType::Item, "STAT0001")["dateEnacted"],
        "1998-07-01"
    );
    let read_patent = reader_data(&dir, EntityType::Item, "PATN0001");
    assert_eq!(read_patent["filingDate"], "2019-01-10");
    assert_eq!(read_patent["issueDate"], "June 15, 2021");
    assert_eq!(read_patent["priorityDate"], "May 1, 2018");
    assert_eq!(read_patent["accessDate"], "2024-05-01 08:00:00");

    // Re-applying unchanged data is a no-op.
    let res = apply_ok(
        &writer,
        vec![
            wi("BOOK0001", book),
            wi("CASE0001", case_item),
            wi("STAT0001", statute),
            wi("PATN0001", patent),
        ],
    );
    assert!(res.iter().all(|r| r.ok && r.changed == Some(false)));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zotero10_plain_text_original_and_priority_dates_read_and_are_not_rewritten_unchanged() {
    let dir = create_minimal_zotero_dir();
    let writer = ZoteroDbWriter::new(opts(&dir));

    let book = json!({
        "itemType": "book",
        "title": "Origin",
        "date": "2009",
        "originalDate": "1859"
    });
    let patent = json!({
        "itemType": "patent",
        "title": "Sensor",
        "priorityDate": "May 1, 2018"
    });
    apply_ok(
        &writer,
        vec![wi("Z10BOOK1", book.clone()), wi("Z10PAT01", patent.clone())],
    );

    // Replace stored multipart rows with Zotero 10 plain-text values.
    {
        let conn = raw(&dir);
        for (key, field, plain) in [
            ("Z10BOOK1", "originalDate", "1859"),
            ("Z10PAT01", "priorityDate", "May 1, 2018"),
        ] {
            conn.execute(
                "INSERT OR IGNORE INTO itemDataValues (value) VALUES (?)",
                [plain],
            )
            .unwrap();
            conn.execute(
                "UPDATE itemData SET valueID = (SELECT valueID FROM itemDataValues WHERE value = ?)
                 WHERE itemID = (SELECT itemID FROM items WHERE key = ?)
                   AND fieldID = (SELECT fieldID FROM fieldsCombined WHERE fieldName = ?)",
                [plain, key, field],
            )
            .unwrap();
        }
    }

    assert_eq!(
        reader_data(&dir, EntityType::Item, "Z10BOOK1")["originalDate"],
        "1859"
    );
    assert_eq!(
        reader_data(&dir, EntityType::Item, "Z10PAT01")["priorityDate"],
        "May 1, 2018"
    );

    // Unchanged re-apply must be a no-op and keep Zotero 10's plain storage untouched.
    let noop = apply_ok(
        &writer,
        vec![wi("Z10BOOK1", book.clone()), wi("Z10PAT01", patent.clone())],
    );
    assert!(noop.iter().all(|r| r.ok && r.changed == Some(false)));
    assert_eq!(item_fields(&dir, "Z10BOOK1")["originalDate"], "1859");
    assert_eq!(item_fields(&dir, "Z10PAT01")["priorityDate"], "May 1, 2018");

    // Editing another field must still leave the unchanged plain-text date untouched.
    let mut edited_book = book.clone();
    edited_book["title"] = json!("Origin (edited)");
    let res = apply_ok(&writer, vec![wi("Z10BOOK1", edited_book.clone())]);
    assert!(res[0].ok && res[0].changed == Some(true));
    assert_eq!(item_fields(&dir, "Z10BOOK1")["title"], "Origin (edited)");
    assert_eq!(item_fields(&dir, "Z10BOOK1")["originalDate"], "1859");

    // Actually editing originalDate writes Zotero's multipart format.
    edited_book["originalDate"] = json!("1860");
    let res = apply_ok(&writer, vec![wi("Z10BOOK1", edited_book)]);
    assert!(res[0].ok && res[0].changed == Some(true));
    assert_eq!(
        item_fields(&dir, "Z10BOOK1")["originalDate"],
        "1860-00-00 1860"
    );

    // User display dates starting with "YYYY-MM-DD " are still encoded with a multipart prefix
    // so reading back never strips the start date.
    let ranged = json!({
        "itemType": "book",
        "title": "Conference Proceedings",
        "date": "2020-05-04 - 2020-05-06",
        "originalDate": "2020-05-04 (revised)"
    });
    apply_ok(&writer, vec![wi("RNGDATE1", ranged.clone())]);
    assert_eq!(
        item_fields(&dir, "RNGDATE1")["date"],
        "2020-05-04 2020-05-04 - 2020-05-06"
    );
    assert_eq!(
        item_fields(&dir, "RNGDATE1")["originalDate"],
        "2020-05-04 2020-05-04 (revised)"
    );
    let read_ranged = reader_data(&dir, EntityType::Item, "RNGDATE1");
    assert_eq!(read_ranged["date"], "2020-05-04 - 2020-05-06");
    assert_eq!(read_ranged["originalDate"], "2020-05-04 (revised)");
    let noop_ranged = apply_ok(&writer, vec![wi("RNGDATE1", ranged)]);
    assert!(noop_ranged[0].ok && noop_ranged[0].changed == Some(false));

    let _ = std::fs::remove_dir_all(&dir);
}
