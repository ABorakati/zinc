//! Port of `core/test/searches/perf.test.ts`: 30,000 items, 18 advanced searches and 3 quick searches,
//! each answering in under 200 ms.
//!
//! The thresholds are wall-clock numbers: like the TS test, this one is skipped when the `CI` environment
//! variable is set (shared runners are slower and noisier). `SEARCH_PERF_N` changes the item count.

use std::time::Instant;

use serde_json::json;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::items::{list_items, ExtraFilter, ListOptions};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_search::searches::eval::{compile_search_now, format_iso_utc_secs};
use zn_search::searches::types::{
    MatchMode, Operator, SearchCondition, SearchDefinition, SearchOptions,
};

const WORDS: [&str; 16] = [
    "alpha", "beta", "gamma", "delta", "kidney", "liver", "cohort", "trial", "imaging", "genome",
    "surgery", "outcome", "network", "protein", "cancer", "stroke",
];

fn base36(mut n: usize) -> String {
    if n == 0 {
        return "0".to_owned();
    }
    let digits = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut out = Vec::new();
    while n > 0 {
        out.push(digits[n % 36] as char);
        n /= 36;
    }
    out.iter().rev().collect()
}

fn key_of(i: usize) -> String {
    format!("K{:0>7}", base36(i))
}

fn cond(field: &str, operator: Operator, value: &str) -> SearchCondition {
    SearchCondition {
        field: field.to_owned(),
        operator,
        value: value.to_owned(),
    }
}

fn text(s: impl Into<String>) -> SqlValue {
    SqlValue::Text(s.into())
}

fn build_library(n: usize) -> RusqliteBackend {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    db.execute(
        "INSERT INTO collections(key, name) VALUES('PERFCOL1', 'perf')",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO collections(key, name, parent_key) VALUES('PERFCOL2', 'perf sub', 'PERFCOL1')",
        &[],
    )
    .unwrap();

    db.begin_transaction().unwrap();
    for i in 0..n {
        let key = key_of(i);
        let w = |m: usize| WORDS[(i * m) % 16];
        let title = format!("{} {} study {i}", w(1), w(7));
        let added = format_iso_utc_secs(1_600_000_000_000 + (i as i64) * 600_000);
        let item_type = if i % 5 == 0 { "book" } else { "journalArticle" };
        let year = 1980 + (i % 45) as i64;
        let data = json!({
            "key": key,
            "itemType": item_type,
            "title": title,
            "abstractNote": format!("{} {} results in {} patients", w(3), w(5), w(11)),
            "date": format!("{year}-0{}-1{}", 1 + (i % 9), i % 10),
            "publicationTitle": format!("Journal of {}", w(2)),
            "DOI": format!("10.1000/{i}"),
            "creators": [
                { "creatorType": "author", "firstName": format!("First{}", i % 97), "lastName": format!("Author{}", i % 500) },
                { "creatorType": "author", "firstName": "Co", "lastName": format!("Writer{}", i % 300) },
            ],
        });
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified)
             VALUES(?, ?, NULL, ?, ?, ?, ?, ?, ?, ?)",
            &[
                text(key.clone()),
                text(item_type),
                text(title),
                text(format!("Author{} et al.", i % 500)),
                SqlValue::Integer(year),
                text(format!("Journal of {}", w(2))),
                text(data.to_string()),
                text(added.clone()),
                text(added.clone()),
            ],
        )
        .unwrap();
        let add_tag = |tag: String| {
            db.execute(
                "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                &[text(key.clone()), text(tag)],
            )
            .unwrap();
        };
        add_tag(w(1).to_owned());
        if i % 4 == 0 {
            add_tag(format!("tag{}", i % 50));
        }
        if i % 3 == 0 {
            db.execute(
                "INSERT INTO collection_items VALUES(?, ?)",
                &[
                    text(if i % 2 == 1 { "PERFCOL1" } else { "PERFCOL2" }),
                    text(key.clone()),
                ],
            )
            .unwrap();
        }
        let insert_child = |child_key: &str, child_type: &str, child_data: String| {
            db.execute(
                "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified) VALUES(?, ?, ?, 'child', ?, ?, ?)",
                &[
                    text(child_key),
                    text(child_type),
                    text(key.clone()),
                    text(child_data),
                    text(added.clone()),
                    text(added.clone()),
                ],
            )
            .unwrap();
        };
        if i % 2 == 0 {
            let ak = format!("A{}", &key[1..]);
            insert_child(
                &ak,
                "attachment",
                json!({ "key": ak, "itemType": "attachment", "title": "child" }).to_string(),
            );
            db.execute(
                "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'imported_file', ?, NULL)",
                &[
                    text(ak.clone()),
                    text(if i % 4 == 0 { "application/pdf" } else { "text/html" }),
                ],
            )
            .unwrap();
            db.execute(
                "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, 'zotero-cache', '2024-01-01T00:00:00Z')",
                &[
                    text(ak),
                    text(format!("{} {} full text content number {i}", w(1), w(9))),
                ],
            )
            .unwrap();
        }
        if i % 3 == 0 {
            let nk = format!("N{}", &key[1..]);
            insert_child(
                &nk,
                "note",
                json!({ "key": nk, "itemType": "note", "note": format!("<p>note about {} {i}</p>", w(4)) })
                    .to_string(),
            );
        }
    }
    db.commit().unwrap();

    // Set-based index build (the per-item rebuild is quadratic on this synthetic shape).
    for sql in [
        "CREATE TEMP TABLE t_tags AS SELECT item_key AS k, group_concat(tag, ' ') AS v FROM item_tags GROUP BY item_key",
        "CREATE TEMP TABLE t_notes AS SELECT parent_key AS k, group_concat(json_extract(data, '$.note'), ' ') AS v FROM items WHERE item_type = 'note' GROUP BY parent_key",
        "CREATE TEMP TABLE t_ft AS SELECT a.parent_key AS k, group_concat(f.content, ' ') AS v FROM fulltext f JOIN items a ON a.key = f.attachment_key GROUP BY a.parent_key",
        "CREATE INDEX t_tags_k ON t_tags(k)",
        "CREATE INDEX t_notes_k ON t_notes(k)",
        "CREATE INDEX t_ft_k ON t_ft(k)",
        "DELETE FROM search",
        "INSERT INTO search(rowid, title, creators, abstract, publication, tags, notes, fulltext)
         SELECT i.rowid, i.title, '', json_extract(i.data, '$.abstractNote'), i.publication,
                COALESCE(tg.v, ''), COALESCE(nt.v, ''), COALESCE(ft.v, '')
         FROM items i LEFT JOIN t_tags tg ON tg.k = i.key LEFT JOIN t_notes nt ON nt.k = i.key LEFT JOIN t_ft ft ON ft.k = i.key
         WHERE i.parent_key IS NULL",
    ] {
        db.execute(sql, &[]).unwrap();
    }
    zn_db::migrations::rebuild_quick_index(&db).unwrap();
    zn_db::migrations::rebuild_quick_all(&db).unwrap();
    zn_db::migrations::rebuild_tag_trigram(&db).unwrap();
    db
}

struct Case {
    name: &'static str,
    conditions: Vec<SearchCondition>,
    options: SearchOptions,
}

fn cases() -> Vec<Case> {
    let all = SearchOptions::default();
    vec![
        Case {
            name: "title contains",
            conditions: vec![cond("title", Operator::Contains, "kidney")],
            options: all,
        },
        Case {
            name: "creator is",
            conditions: vec![cond("creator", Operator::Is, "Author42")],
            options: all,
        },
        Case {
            name: "creator contains",
            conditions: vec![cond("creator", Operator::Contains, "Writer7")],
            options: all,
        },
        Case {
            name: "tag + year",
            conditions: vec![
                cond("tag", Operator::Is, "cancer"),
                cond("year", Operator::IsAfter, "2000"),
            ],
            options: all,
        },
        Case {
            name: "tag isNot",
            conditions: vec![cond("tag", Operator::IsNot, "cancer")],
            options: all,
        },
        Case {
            name: "collection + subcollections",
            conditions: vec![cond("collection", Operator::Is, "PERFCOL1")],
            options: SearchOptions {
                search_subcollections: true,
                ..all
            },
        },
        Case {
            name: "date isAfter",
            conditions: vec![cond("date", Operator::IsAfter, "2010-03")],
            options: all,
        },
        Case {
            name: "dateAdded isInTheLast",
            conditions: vec![cond("dateAdded", Operator::IsInTheLast, "50 years")],
            options: all,
        },
        Case {
            name: "publicationTitle contains",
            conditions: vec![cond("publicationTitle", Operator::Contains, "kidney")],
            options: all,
        },
        Case {
            name: "DOI is",
            conditions: vec![cond("DOI", Operator::Is, "10.1000/12345")],
            options: all,
        },
        Case {
            name: "itemType + title",
            conditions: vec![
                cond("itemType", Operator::Is, "book"),
                cond("title", Operator::Contains, "genome"),
            ],
            options: all,
        },
        Case {
            name: "anyField contains",
            conditions: vec![cond("anyField", Operator::Contains, "patients")],
            options: all,
        },
        Case {
            name: "anyField rare",
            conditions: vec![cond("anyField", Operator::Contains, "Author499")],
            options: all,
        },
        Case {
            name: "fulltext",
            conditions: vec![cond("fulltextContent", Operator::Contains, "kidney")],
            options: all,
        },
        Case {
            name: "note",
            conditions: vec![cond("note", Operator::Contains, "network")],
            options: all,
        },
        Case {
            name: "attachmentFileType",
            conditions: vec![cond("attachmentFileType", Operator::Is, "pdf")],
            options: all,
        },
        Case {
            name: "any of 3",
            conditions: vec![
                cond("title", Operator::Contains, "liver"),
                cond("tag", Operator::Is, "tag7"),
                cond("creator", Operator::Is, "Writer9"),
            ],
            options: SearchOptions {
                match_mode: MatchMode::Any,
                ..all
            },
        },
        Case {
            name: "title + family lift",
            conditions: vec![cond("title", Operator::Contains, "child")],
            options: SearchOptions {
                include_parents_and_children: true,
                ..all
            },
        },
    ]
}

fn run_advanced(db: &RusqliteBackend, case: &Case, sort: &str, dir: &str) -> i64 {
    let def = SearchDefinition {
        conditions: case.conditions.clone(),
        options: case.options,
    };
    let compiled = compile_search_now(db, &def).unwrap();
    let opts = ListOptions {
        sort: Some(sort.to_owned()),
        dir: Some(dir.to_owned()),
        limit: Some(100),
        offset: Some(0),
        extra_filter: Some(ExtraFilter {
            sql: compiled.sql,
            params: compiled.params,
            include_trash: compiled.include_trash,
        }),
        ..Default::default()
    };
    list_items(db, &opts).unwrap().total
}

#[test]
fn typical_advanced_and_quick_searches_stay_under_200ms_on_many_items() {
    if std::env::var_os("CI").is_some() {
        eprintln!("skipped: wall-clock thresholds are not reliable on shared CI runners");
        return;
    }
    let n: usize = std::env::var("SEARCH_PERF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30_000);
    let db = build_library(n);

    let mut lines = Vec::new();
    for case in cases() {
        run_advanced(&db, &case, "title", "asc"); // warm up
        let t = Instant::now();
        let total = run_advanced(&db, &case, "dateAdded", "desc");
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        lines.push(format!("{:<30} total={total:>6}  {ms:.1}ms", case.name));
        assert!(total > 0, "{}: no results", case.name);
        assert!(ms < 200.0, "{}: {ms:.1}ms\n{}", case.name, lines.join("\n"));
    }
    eprintln!("advanced search perf on {n} items:\n{}", lines.join("\n"));

    for (q, mode) in [
        ("kidney", "fields"),
        ("genome", "everything"),
        ("protein imaging", "everything"),
    ] {
        let list = |db: &RusqliteBackend| {
            list_items(
                db,
                &ListOptions {
                    q: Some(q.to_owned()),
                    qmode: Some(mode.to_owned()),
                    limit: Some(100),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        list(&db); // warm up
        let t = Instant::now();
        let r = list(&db);
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        eprintln!("quick {mode:<10} \"{q}\" total={} {ms:.1}ms", r.total);
        assert!(ms < 200.0, "quick {mode} \"{q}\": {ms:.1}ms");
    }
}
