// Parity tests for core/test/import/zotero.test.ts ("importZotero" group).
// Included at the end of `mod tests` in zotero.rs, so `TempDir`, `build_zotero_fixture`, `RusqliteBackend`,
// `ImportOptions`, `import_zotero`, `SqlBackend`, `SqlValue`, `Value` and `join_path` are in scope.

/// One import of the shared fixture plus a read handle on the result. `db` is declared before `tmp` so the
/// connection closes before the temp folder is removed.
struct ParityImport {
    db: RusqliteBackend,
    zdir: String,
    base: String,
    _tmp: TempDir,
}

fn parity_options(zdir: &str, base: &str, target: &str, replace: bool) -> ImportOptions {
    ImportOptions {
        zotero_dir: zdir.to_owned(),
        target_db_path: target.to_owned(),
        replace,
        base_attachment_path: Some(base.to_owned()),
        search_roots: Some(vec![base.to_owned()]),
        ..Default::default()
    }
}

fn parity_import() -> ParityImport {
    let tmp = TempDir::new("zn-zimp-parity");
    let (zdir, base, target) = build_zotero_fixture(&tmp.0);
    import_zotero(&parity_options(&zdir, &base, &target, false), None).unwrap();
    let db = RusqliteBackend::open_file(&target).unwrap();
    ParityImport {
        db,
        zdir,
        base,
        _tmp: tmp,
    }
}

impl ParityImport {
    /// The `items` row and its parsed `data` JSON.
    fn item(&self, key: &str) -> (zn_base::traits::SqlRow, Value) {
        let rows = self
            .db
            .query_rows(
                "SELECT * FROM items WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )
            .unwrap();
        let row = rows.into_iter().next().unwrap_or_else(|| panic!("no item {key}"));
        let data: Value = serde_json::from_str(row.get_str("data").unwrap()).unwrap();
        (row, data)
    }

    fn attachment(&self, key: &str) -> zn_base::traits::SqlRow {
        self.db
            .query_rows(
                "SELECT * FROM attachments WHERE item_key = ?",
                &[SqlValue::Text(key.to_owned())],
            )
            .unwrap()
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("no attachment {key}"))
    }

    fn count(&self, sql: &str) -> i64 {
        self.db.query_rows(sql, &[]).unwrap()[0].get_i64("c").unwrap()
    }
}

#[test]
fn parity_journal_article_data_json_and_columns() {
    let imp = parity_import();
    let (row, data) = imp.item("ITEM0001");
    assert_eq!(data["key"], "ITEM0001");
    assert_eq!(data["version"], 100);
    assert_eq!(data["itemType"], "journalArticle");
    assert_eq!(data["title"], "Deep learning in surgery");
    assert_eq!(data["date"], "May 2019");
    assert_eq!(data["publicationTitle"], "J Surg");
    assert_eq!(data["url"], "https://example.org/x");
    assert_eq!(
        data["creators"],
        serde_json::json!([
            { "creatorType": "author", "firstName": "Ada", "lastName": "Smith" },
            { "creatorType": "author", "firstName": "Bo", "lastName": "Jones" },
            { "creatorType": "editor", "firstName": "Ed", "lastName": "Editor" },
        ])
    );
    assert_eq!(
        data["tags"],
        serde_json::json!([{ "tag": "auto", "type": 1 }, { "tag": "ml" }])
    );
    assert_eq!(data["collections"], serde_json::json!(["COLL0001", "COLL0002"]));
    assert_eq!(data["dateAdded"], "2020-01-02T03:04:05Z");
    assert_eq!(data["dateModified"], "2021-01-02T03:04:05Z");
    assert_eq!(data["relations"]["dc:relation"].as_array().unwrap().len(), 2);
    // a publicationsItems row marks the item as part of My Publications
    assert_eq!(data["inPublications"], true);
    assert!(imp.item("ITEM0002").1.get("inPublications").is_none());
    assert_eq!(row.get_str("creators_summary"), Some("Smith and Jones"));
    assert_eq!(row.get_i64("year"), Some(2019));
    assert_eq!(row.get_str("publication"), Some("J Surg"));
    assert_eq!(row.get_i64("deleted"), Some(0));
    assert_eq!(row.get_i64("version"), Some(100));
}

#[test]
fn parity_single_field_creator_book_section_publication_and_trash_flag() {
    let imp = parity_import();
    let (row, data) = imp.item("ITEM0002");
    assert_eq!(
        data["creators"][0],
        serde_json::json!({ "creatorType": "author", "name": "WHO" })
    );
    assert_eq!(row.get_str("publication"), Some("Some Book"));
    assert_eq!(row.get_str("creators_summary"), Some("WHO et al."));
    assert_eq!(row.get_i64("deleted"), Some(1));
}

#[test]
fn parity_note_import() {
    let imp = parity_import();
    let (row, data) = imp.item("NOTE0001");
    assert_eq!(data["note"], "<div>My note</div>");
    assert_eq!(data["parentItem"], "ITEM0001");
    assert_eq!(row.get_str("parent_key"), Some("ITEM0001"));
    assert_eq!(row.get_str("title"), Some("My note"));
    assert!(data.get("collections").is_none());
}

#[test]
fn parity_attachments_and_path_resolution() {
    let imp = parity_import();

    let a1 = imp.attachment("ATT00001");
    assert_eq!(a1.get_str("link_mode"), Some("imported_file"));
    assert_eq!(
        a1.get_str("path").unwrap(),
        join_path(&imp.zdir, &["storage", "ATT00001", "paper.pdf"])
    );

    // the storage folder exists but holds no file: path stays empty, mode comes from the row
    let a2 = imp.attachment("ATT00002");
    assert_eq!(a2.get("path"), Some(&SqlValue::Null));
    assert_eq!(a2.get_str("link_mode"), Some("imported_url"));

    let link = imp.attachment("LINK0001");
    assert_eq!(link.get_str("link_mode"), Some("linked_file"));
    let got = link.get_str("path").unwrap().replace('\\', "/").to_lowercase();
    let want = format!("{}/linked.pdf", imp.base.replace('\\', "/")).to_lowercase();
    assert_eq!(got, want);

    let (_, d) = imp.item("ATT00001");
    assert_eq!(d["itemType"], "attachment");
    assert_eq!(d["linkMode"], "imported_file");
    assert_eq!(d["contentType"], "application/pdf");
    assert_eq!(d["charset"], "utf-8");
    assert_eq!(d["filename"], "paper.pdf");
    assert_eq!(d["md5"], "abc123");
    assert_eq!(d["parentItem"], "ITEM0001");
    assert_eq!(d["title"], "paper");
}

#[test]
fn parity_annotation_reader_json() {
    let imp = parity_import();
    let rows = imp.db.query_rows("SELECT * FROM annotations", &[]).unwrap();
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.get_str("key"), Some("ANNOT001"));
    assert_eq!(r.get_str("attachment_key"), Some("ATT00001"));
    let data: Value = serde_json::from_str(r.get_str("data").unwrap()).unwrap();
    assert_eq!(
        data,
        serde_json::json!({
            "id": "ANNOT001",
            "type": "highlight",
            "color": "#ffd400",
            "sortIndex": "00000|000001|00002",
            "position": { "pageIndex": 2, "rects": [[1, 2, 3, 4]] },
            "text": "highlighted",
            "comment": "my comment",
            "tags": [{ "name": "hl" }],
            "pageLabel": "3",
            "dateModified": "2020-01-02T03:04:09Z",
        })
    );
}

#[test]
fn parity_collections_links_tags_fulltext_meta_and_search_count() {
    let imp = parity_import();

    let colls = imp
        .db
        .query_rows("SELECT key, parent_key FROM collections ORDER BY key", &[])
        .unwrap();
    assert_eq!(colls.len(), 2);
    assert_eq!(colls[0].get_str("key"), Some("COLL0001"));
    assert_eq!(colls[0].get("parent_key"), Some(&SqlValue::Null));
    assert_eq!(colls[1].get_str("key"), Some("COLL0002"));
    assert_eq!(colls[1].get_str("parent_key"), Some("COLL0001"));

    assert_eq!(imp.count("SELECT COUNT(*) AS c FROM collection_items"), 2);

    let tags = imp
        .db
        .query_rows("SELECT tag, type FROM item_tags ORDER BY tag", &[])
        .unwrap();
    assert_eq!(tags.len(), 2);
    assert_eq!(tags[0].get_str("tag"), Some("auto"));
    assert_eq!(tags[0].get_i64("type"), Some(1));
    assert_eq!(tags[1].get_str("tag"), Some("ml"));
    assert_eq!(tags[1].get_i64("type"), Some(0));

    let ft = imp.db.query_rows("SELECT * FROM fulltext", &[]).unwrap();
    assert_eq!(ft.len(), 1);
    assert_eq!(ft[0].get_str("attachment_key"), Some("ATT00001"));
    assert_eq!(ft[0].get_str("content"), Some("hello full text"));
    assert_eq!(ft[0].get_str("source"), Some("zotero-cache"));

    let at = imp
        .db
        .query_rows("SELECT value FROM meta WHERE name = 'zotero_import_at'", &[])
        .unwrap();
    let stamp = at[0].get_str("value").unwrap();
    let b = stamp.as_bytes();
    assert!(
        b.len() > 5 && b[..4].iter().all(u8::is_ascii_digit) && b[4] == b'-',
        "zotero_import_at should be an ISO timestamp, got {stamp}"
    );

    // the import builds the full-text index itself (no triggers): one row per top-level item
    assert_eq!(
        imp.count("SELECT COUNT(*) AS c FROM search"),
        imp.count(
            "SELECT COUNT(*) AS c FROM items WHERE parent_key IS NULL AND item_type NOT IN ('attachment','note','annotation')"
        )
    );
    assert!(imp.count("SELECT COUNT(*) AS c FROM search WHERE search MATCH 'hello'") > 0);
}

#[test]
fn parity_refuses_to_overwrite_without_replace_and_replaces_with_it() {
    let tmp = TempDir::new("zn-zimp-parity");
    let (zdir, base, target) = build_zotero_fixture(&tmp.0);
    import_zotero(&parity_options(&zdir, &base, &target, false), None).unwrap();
    let before = std::fs::read(&target).unwrap();

    let err = import_zotero(
        &ImportOptions {
            zotero_dir: zdir.clone(),
            target_db_path: target.clone(),
            base_attachment_path: Some(base.clone()),
            disable_fallback_search: true,
            ..Default::default()
        },
        None,
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("replace"), "message should tell the user to pass replace: {msg}");
    assert!(msg.contains("already exists"), "message should say the file exists: {msg}");
    assert_eq!(std::fs::read(&target).unwrap(), before);

    let again = import_zotero(&parity_options(&zdir, &base, &target, true), None).unwrap();
    assert_eq!(again.counts.items, 6);
}

#[test]
fn parity_replace_validates_source_first_and_leaves_no_stray_file() {
    let tmp = TempDir::new("zn-zimp-parity");
    let (zdir, base, target) = build_zotero_fixture(&tmp.0);
    import_zotero(&parity_options(&zdir, &base, &target, false), None).unwrap();

    let before = std::fs::read(&target).unwrap();
    let empty = tmp.0.join("no-zotero-here");
    std::fs::create_dir_all(&empty).unwrap();
    let err = import_zotero(
        &ImportOptions {
            zotero_dir: empty.to_string_lossy().into_owned(),
            target_db_path: target.clone(),
            replace: true,
            base_attachment_path: Some(base.clone()),
            disable_fallback_search: true,
            ..Default::default()
        },
        None,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("zotero.sqlite"),
        "message should name the missing file: {err}"
    );
    // the existing library is untouched and no half-built file stays next to it
    assert_eq!(std::fs::read(&target).unwrap(), before);
    let out_dir = tmp.0.join("out");
    let stray_after_failure: Vec<String> = std::fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(|e| Some(e.ok()?.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.contains("importing"))
        .collect();
    assert!(stray_after_failure.is_empty(), "stray files: {stray_after_failure:?}");

    // and a good replace leaves no -wal/-shm/aside files behind
    import_zotero(&parity_options(&zdir, &base, &target, true), None).unwrap();
    let stray_after_replace: Vec<String> = std::fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(|e| Some(e.ok()?.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.contains("importing") || n.contains("replaced"))
        .collect();
    assert!(stray_after_replace.is_empty(), "stray files: {stray_after_replace:?}");
}

#[test]
fn an_annotation_keeps_its_automatic_tags_and_whose_it_is() {
    let tmp = TempDir::new("zn-zimp-external");
    let (zdir, base, target) = build_zotero_fixture(&tmp.0);
    let zotero = RusqliteBackend::open_file(&join_path(&zdir, &["zotero.sqlite"])).unwrap();
    zotero
        .execute_batch(
            "ALTER TABLE itemAnnotations ADD COLUMN isExternal INT;
             UPDATE itemAnnotations SET isExternal = 1;
             INSERT INTO itemTags VALUES (5,2,1);",
        )
        .unwrap();
    drop(zotero);
    import_zotero(&parity_options(&zdir, &base, &target, false), None).unwrap();
    let db = RusqliteBackend::open_file(&target).unwrap();
    let rows = db.query_rows("SELECT data FROM annotations", &[]).unwrap();
    let data: Value = serde_json::from_str(rows[0].get_str("data").unwrap()).unwrap();
    assert_eq!(data["isExternal"], true);
    let mut tags = data["tags"].as_array().unwrap().clone();
    tags.sort_by_key(|tag| tag["name"].to_string());
    assert_eq!(tags, [serde_json::json!({ "name": "auto", "type": 1 }), serde_json::json!({ "name": "hl" })]);
}
