//! Toolbar quick-search SQL compilation (trigram FTS5, `<3`-char LIKE fallback,
//! `fields` / `everything` modes, and `rebuild_quick_index` wrapper).
//!
//! Mirrors `assertQuickMode` / `quickSearchClause` in `core/src/searches/compile.ts`
//! and the `titleCreatorYear` trigram/LIKE logic in `core/src/db.ts`.

use serde::{Deserialize, Serialize};

use zn_base::error::CoreResult;
use crate::search::query::{fts5_escape_trigram, parse_query, sanitize_query};
use crate::searches::eval::{compile_any_field_contains, like_esc};
use crate::searches::store::ensure_search_schema;
use crate::searches::types::QuickSearchMode;
use zn_base::traits::{SqlBackend, SqlValue};

const ESC: &str = "ESCAPE '\\'";
const MAX_QUICK_TERMS: usize = 16;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuickSearchClause {
    pub sql: String,
    pub params: Vec<SqlValue>,
}

pub fn assert_quick_mode(mode: &str) -> CoreResult<QuickSearchMode> {
    QuickSearchMode::parse(mode)
}

/// Checks whether this library database has the `quick_search` trigram virtual table (migration 3).
pub fn has_quick_index(db: &dyn SqlBackend) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'quick_search'",
        &[],
    )?;
    Ok(!rows.is_empty())
}

/// Rebuilds the `quick_search` trigram index from `items` and `bbt_keys`.
pub fn rebuild_quick_index(db: &dyn SqlBackend) -> CoreResult<()> {
    zn_db::migrations::rebuild_quick_index(db)
}

#[inline]
fn split_js_ws(q: &str) -> impl Iterator<Item = &str> {
    q.split(|c: char| c.is_whitespace() || c == '\u{FEFF}')
        .filter(|s| !s.is_empty())
}

/// `WHERE` fragment (over items alias `i`) for the toolbar search box (`compile.ts::quickSearchClause`).
///
/// Every word must match. `fields`: any field, citation key or tag. `everything`: also child notes and extracted full text.
/// `quick_all`: use the `quick_all` trigram index (all text fields + creator names, migration 7) for
/// terms >= 3 chars instead of the `json_each(i.data)` scan. `quick_all` holds no citation keys or
/// tags, so those stay on `bbt_keys` / `item_tags` LIKE in both paths.
pub fn quick_search_clause(
    q: &str,
    mode: QuickSearchMode,
    quick_all: bool,
) -> CoreResult<QuickSearchClause> {
    let mut params = Vec::new();
    let mut parts = Vec::new();

    for term in split_js_ws(q).take(MAX_QUICK_TERMS) {
        if mode == QuickSearchMode::TitleCreatorYear {
            let like = format!("%{}%", like_esc(term));
            parts.push(format!(
                "(i.title LIKE ? {ESC} OR i.creators_summary LIKE ? {ESC} OR CAST(i.year AS TEXT) LIKE ? {ESC})"
            ));
            params.push(SqlValue::Text(like.clone()));
            params.push(SqlValue::Text(like.clone()));
            params.push(SqlValue::Text(like));
            continue;
        }

        // A NUL would end the FTS5 string early; it never appears in indexed text.
        let clean = term.replace('\0', "");
        let mut part = if quick_all && clean.chars().count() >= 3 {
            params.push(SqlValue::Text(format!("\"{}\"", clean.replace('"', "\"\""))));
            let like = SqlValue::Text(format!("%{}%", like_esc(term)));
            params.push(like.clone());
            params.push(like);
            format!(
                "(i.rowid IN (SELECT rowid FROM quick_all WHERE quick_all MATCH ?) OR i.key IN (SELECT item_key FROM bbt_keys WHERE key LIKE ? {ESC}) OR EXISTS (SELECT 1 FROM item_tags t WHERE t.item_key = i.key AND t.tag LIKE ? {ESC}))"
            )
        } else {
            compile_any_field_contains(term, &mut params)?
        };
        if mode == QuickSearchMode::Everything && !parse_query(&clean).is_empty() {
            let mut m = sanitize_query(&clean);
            if m.ends_with('"') {
                m.push('*');
            }
            part = format!("({part} OR i.rowid IN (SELECT rowid FROM search WHERE search MATCH ?))");
            params.push(SqlValue::Text(m));
        }
        parts.push(format!("COALESCE({part}, 0)"));
    }

    Ok(QuickSearchClause {
        sql: if parts.is_empty() {
            "1".to_owned()
        } else {
            parts.join(" AND ")
        },
        params,
    })
}

/// Full `db.ts` quick-search filter: uses the `quick_search` trigram index for terms >= 3 chars
/// in `titleCreatorYear` mode (with LIKE + `bbt_keys` fallback for < 3 chars or pre-migration-3 DBs),
/// and ensures search schema + `quick_search_clause` for `fields` / `everything`.
pub fn quick_search_sql(
    db: &dyn SqlBackend,
    q: &str,
    mode: QuickSearchMode,
) -> CoreResult<QuickSearchClause> {
    if mode != QuickSearchMode::TitleCreatorYear {
        ensure_search_schema(db)?;
        let quick_all = zn_db::migrations::has_quick_all(db)?;
        return quick_search_clause(q, mode, quick_all);
    }

    let trigram = has_quick_index(db)?;
    let mut parts = Vec::new();
    let mut params = Vec::new();

    for term in split_js_ws(q) {
        if trigram && term.chars().count() >= 3 {
            parts.push("i.rowid IN (SELECT rowid FROM quick_search WHERE quick_search MATCH ?)".to_owned());
            params.push(SqlValue::Text(fts5_escape_trigram(term)));
            continue;
        }
        let like = format!("%{}%", like_esc(term));
        parts.push(format!(
            "(i.title LIKE ? {ESC} OR i.creators_summary LIKE ? {ESC} OR CAST(i.year AS TEXT) LIKE ? {ESC} OR i.key IN (SELECT item_key FROM bbt_keys WHERE key LIKE ? {ESC}))"
        ));
        for _ in 0..4 {
            params.push(SqlValue::Text(like.clone()));
        }
    }

    Ok(QuickSearchClause {
        sql: if parts.is_empty() {
            "1".to_owned()
        } else {
            parts.join(" AND ")
        },
        params,
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use crate::search::fts::rebuild_search_index;
    use serde_json::{Value, json};

    const WORDS: &[&str] = &[
        "pancreatic",
        "resection",
        "survival",
        "cohort",
        "Machine",
        "learning",
        "KIDNEY",
        "50%_off",
        "say \"hi\"",
        "naïve",
        "École",
        "x1",
    ];

    fn seed_item(db: &dyn SqlBackend, key: &str, title: &str, year: i64, last_name: &str) {
        let cs = last_name.to_owned();
        let data = json!({
            "key": key,
            "itemType": "journalArticle",
            "title": title,
            "date": year.to_string(),
            "creators": [{ "creatorType": "author", "firstName": "A", "lastName": last_name }],
            "dateAdded": "2024-01-01T00:00:00Z",
            "dateModified": "2024-01-01T00:00:00Z",
        });
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, data, date_added, date_modified, deleted) \
             VALUES(?, 'journalArticle', NULL, ?, ?, ?, ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(title.to_owned()),
                SqlValue::Text(cs),
                SqlValue::Integer(year),
                SqlValue::Text(data.to_string()),
            ],
        )
        .unwrap();
    }

    fn seed(db: &dyn SqlBackend, n: usize) {
        for i in 0..n {
            let key = format!("ITEM{i:04}");
            let title = format!("{} {} study {i}", WORDS[i % WORDS.len()], WORDS[(i * 7) % WORDS.len()]);
            let year = 1990 + (i % 35) as i64;
            let last_name = format!("Author{}", i % 40);
            seed_item(db, &key, &title, year, &last_name);
            if i % 3 == 0 {
                db.execute(
                    "INSERT INTO bbt_keys(item_key, key) VALUES(?, ?)",
                    &[
                        SqlValue::Text(key),
                        SqlValue::Text(format!("author{}{year}Key{i}", i % 40)),
                    ],
                )
                .unwrap();
            }
        }
    }

    fn via_like(db: &dyn SqlBackend, q: &str) -> Vec<String> {
        let terms: Vec<&str> = split_js_ws(q).collect();
        let mut wheres = Vec::new();
        let mut params = Vec::new();
        for t in &terms {
            wheres.push(
                "(i.title LIKE ? ESCAPE '\\' OR i.creators_summary LIKE ? ESCAPE '\\' OR CAST(i.year AS TEXT) LIKE ? ESCAPE '\\' OR i.key IN (SELECT item_key FROM bbt_keys WHERE key LIKE ? ESCAPE '\\'))",
            );
            let like = format!("%{}%", like_esc(t));
            for _ in 0..4 {
                params.push(SqlValue::Text(like.clone()));
            }
        }
        let sql = format!(
            "SELECT key FROM items i WHERE parent_key IS NULL AND item_type <> 'annotation' AND deleted = 0 AND {} ORDER BY key",
            wheres.join(" AND ")
        );
        db.query_rows(&sql, &params)
            .unwrap()
            .into_iter()
            .map(|r| r.get_str("key").unwrap().to_owned())
            .collect()
    }

    fn via_quick(db: &dyn SqlBackend, q: &str, mode: QuickSearchMode) -> Vec<String> {
        let clause = quick_search_sql(db, q, mode).unwrap();
        let sql = format!(
            "SELECT i.key FROM items i WHERE i.parent_key IS NULL AND i.item_type <> 'annotation' AND i.deleted = 0 AND i.library_id = 1 AND ({}) ORDER BY i.key",
            clause.sql
        );
        db.query_rows(&sql, &clause.params)
            .unwrap()
            .into_iter()
            .map(|r| r.get_str("key").unwrap().to_owned())
            .collect()
    }

    #[test]
    fn migration_3_created_index_and_triggers() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert!(has_quick_index(&db).unwrap());
        let triggers = db
            .query_rows(
                "SELECT count(*) AS n FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'quick_search_%'",
                &[],
            )
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(triggers, 6);
    }

    #[test]
    fn trigram_matches_like_for_ascii_and_short_terms() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 300);

        let queries = [
            "pancre",
            "PANCRE",
            "resec",
            "sur",
            "cohort",
            "kidney",
            "Machine learning",
            "study 1",
            "Author1",
            "author17",
            "199",
            "1999",
            "key12",
            "50%",
            "%_o",
            "_off",
            "say \"h",
            "\"hi\"",
            "x1",
            "zzzz",
        ];
        for q in queries {
            assert_eq!(
                via_quick(&db, q, QuickSearchMode::TitleCreatorYear),
                via_like(&db, q),
                "q={q}"
            );
        }

        for q in ["x", "x1", "19", "ab", "au", "pancreatic x", "ca 19", "a c"] {
            assert_eq!(
                via_quick(&db, q, QuickSearchMode::TitleCreatorYear),
                via_like(&db, q),
                "short q={q}"
            );
        }

        // non-ASCII
        assert!(!via_quick(&db, "naïve", QuickSearchMode::TitleCreatorYear).is_empty());
        assert_eq!(
            via_quick(&db, "École", QuickSearchMode::TitleCreatorYear),
            via_like(&db, "École")
        );
        assert!(
            via_quick(&db, "école", QuickSearchMode::TitleCreatorYear).len()
                >= via_like(&db, "école").len()
        );
    }

    #[test]
    fn triggers_keep_quick_index_current_and_rebuild_repairs() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed_item(&db, "TRIG0001", "Initial heading", 2001, "Smith");
        assert_eq!(
            via_quick(&db, "initial", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );
        db.execute("UPDATE items SET title = 'Retitled paper' WHERE key = 'TRIG0001'", &[])
            .unwrap();
        assert!(via_quick(&db, "initial", QuickSearchMode::TitleCreatorYear).is_empty());
        assert_eq!(
            via_quick(&db, "retitled", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );

        db.execute("UPDATE items SET creators_summary = 'Nguyen et al.' WHERE key = 'TRIG0001'", &[])
            .unwrap();
        assert_eq!(
            via_quick(&db, "nguyen", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );
        assert!(via_quick(&db, "smith", QuickSearchMode::TitleCreatorYear).is_empty());

        db.execute("UPDATE items SET year = 1987 WHERE key = 'TRIG0001'", &[])
            .unwrap();
        assert_eq!(
            via_quick(&db, "1987", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );
        assert!(via_quick(&db, "2001", QuickSearchMode::TitleCreatorYear).is_empty());

        // BBT keys
        db.execute("INSERT INTO bbt_keys(item_key, key) VALUES('TRIG0001', 'smith2020alpha')", &[])
            .unwrap();
        assert_eq!(
            via_quick(&db, "smith2020alpha", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );
        db.execute("UPDATE bbt_keys SET key = 'jones2021beta' WHERE item_key = 'TRIG0001'", &[])
            .unwrap();
        assert!(via_quick(&db, "smith2020alpha", QuickSearchMode::TitleCreatorYear).is_empty());
        assert_eq!(
            via_quick(&db, "jones2021", QuickSearchMode::TitleCreatorYear),
            vec!["TRIG0001"]
        );
        db.execute("DELETE FROM bbt_keys WHERE item_key = 'TRIG0001'", &[])
            .unwrap();
        assert!(via_quick(&db, "jones2021", QuickSearchMode::TitleCreatorYear).is_empty());

        // Damaged trigram index repaired by rebuild_quick_index
        seed(&db, 60);
        db.execute("DELETE FROM quick_search", &[]).unwrap();
        assert!(via_quick(&db, "pancreatic", QuickSearchMode::TitleCreatorYear).is_empty());
        rebuild_quick_index(&db).unwrap();
        let got = via_quick(&db, "pancreatic", QuickSearchMode::TitleCreatorYear);
        assert!(!got.is_empty());
        assert_eq!(got, via_like(&db, "pancreatic"));
    }

    #[test]
    fn falls_back_to_like_when_quick_search_table_absent() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 80);
        for name in [
            "quick_search_items_ai",
            "quick_search_items_au",
            "quick_search_items_ad",
            "quick_search_bbt_ai",
            "quick_search_bbt_au",
            "quick_search_bbt_ad",
        ] {
            db.execute(&format!("DROP TRIGGER IF EXISTS {name}"), &[]).unwrap();
        }
        for name in [
            "quick_all_items_ai",
            "quick_all_items_au",
            "quick_all_items_ad",
        ] {
            db.execute(&format!("DROP TRIGGER IF EXISTS {name}"), &[]).unwrap();
        }
        db.execute("DROP TABLE quick_search", &[]).unwrap();
        db.execute("DROP TABLE quick_all", &[]).unwrap();
        assert!(!has_quick_index(&db).unwrap());
        assert!(!zn_db::migrations::has_quick_all(&db).unwrap());
        for mode in [
            QuickSearchMode::TitleCreatorYear,
            QuickSearchMode::Everything,
        ] {
            let got = via_quick(&db, "pancreatic", mode);
            assert!(!got.is_empty(), "mode={mode:?}");
            assert_eq!(got, via_like(&db, "pancreatic"), "mode={mode:?}");
        }
    }

    #[test]
    fn quick_all_matches_like_for_fields_and_everything() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 300);

        for q in [
            "pancre",
            "resec",
            "cohort",
            "kidney",
            "Machine learning",
            "study 1",
            "Author1",
            "author17",
            "199",
            "1999",
            "key12",
        ] {
            assert_eq!(
                via_quick(&db, q, QuickSearchMode::Fields),
                via_like(&db, q),
                "fields q={q}"
            );
            let everything = via_quick(&db, q, QuickSearchMode::Everything);
            let like = via_like(&db, q);
            assert!(
                like.iter().all(|k| everything.contains(k)),
                "everything q={q}: {like:?} not subset of {everything:?}"
            );
        }
    }

    #[test]
    fn citation_key_terms_still_match_in_fields_mode() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 30);
        db.execute(
            "INSERT INTO bbt_keys(item_key, key) VALUES('ITEM0001', 'smith2020alpha')",
            &[],
        )
        .unwrap();
        assert_eq!(
            via_quick(&db, "smith2020", QuickSearchMode::Fields),
            via_like(&db, "smith2020")
        );
        assert!(via_quick(&db, "smith2020", QuickSearchMode::Fields)
            .iter()
            .any(|k| k == "ITEM0001"));

        db.execute("DELETE FROM bbt_keys WHERE item_key = 'ITEM0001'", &[])
            .unwrap();
        assert_eq!(
            via_quick(&db, "smith2020", QuickSearchMode::Fields),
            via_like(&db, "smith2020")
        );
        assert!(via_quick(&db, "smith2020", QuickSearchMode::Fields).is_empty());
    }

    #[test]
    fn short_terms_still_use_the_json_fallback() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 300);

        for q in ["x", "x1", "au"] {
            assert_eq!(
                via_quick(&db, q, QuickSearchMode::Fields),
                via_like(&db, q),
                "q={q}"
            );
        }
    }

    #[test]
    fn nul_in_a_term_does_not_break_the_trigram_phrase() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        seed(&db, 300);

        // A NUL would end the FTS5 string early ("unterminated string"); it never appears in indexed text.
        assert_eq!(
            via_quick(&db, "pancre\0", QuickSearchMode::Fields),
            via_quick(&db, "pancre", QuickSearchMode::Fields)
        );
        assert!(!via_quick(&db, "pancre\0", QuickSearchMode::Fields).is_empty());
    }

    #[test]
    fn fields_and_everything_modes_and_validation() {
        assert_eq!(assert_quick_mode("titleCreatorYear").unwrap(), QuickSearchMode::TitleCreatorYear);
        assert_eq!(assert_quick_mode("fields").unwrap(), QuickSearchMode::Fields);
        assert_eq!(assert_quick_mode("everything").unwrap(), QuickSearchMode::Everything);
        assert!(assert_quick_mode("bogus").is_err());

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let data = json!({
            "key": "AAAAAAA1",
            "itemType": "journalArticle",
            "title": "Deep learning",
            "abstractNote": "chest imaging",
            "creators": [{ "creatorType": "author", "lastName": "Smith" }],
            "tags": [{ "tag": "ml" }],
        });
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified, deleted) \
             VALUES('AAAAAAA1', 'journalArticle', 'Deep learning', 'Smith', 2020, ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
            &[SqlValue::Text(data.to_string())],
        )
        .unwrap();
        db.execute("INSERT INTO item_tags(item_key, tag, type) VALUES('AAAAAAA1', 'ml', 0)", &[])
            .unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted) \
             VALUES('ATT00001', 'attachment', 'AAAAAAA1', 'att', '{}', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT00001', 'pulmonary nodules', 'test', '2024-01-01T00:00:00Z')",
            &[],
        )
        .unwrap();
        rebuild_search_index(&db).unwrap();

        assert!(via_quick(&db, "ml", QuickSearchMode::TitleCreatorYear).is_empty());
        assert_eq!(via_quick(&db, "ml", QuickSearchMode::Fields), vec!["AAAAAAA1"]);
        assert_eq!(
            via_quick(&db, "chest imaging", QuickSearchMode::Fields),
            vec!["AAAAAAA1"]
        );
        assert!(via_quick(&db, "pulmonary", QuickSearchMode::Fields).is_empty());
        assert_eq!(
            via_quick(&db, "pulmonary", QuickSearchMode::Everything),
            vec!["AAAAAAA1"]
        );
        assert_eq!(
            via_quick(&db, "pulmon smith", QuickSearchMode::Everything),
            vec!["AAAAAAA1"]
        );

        let empty = quick_search_clause("   ", QuickSearchMode::Fields, true).unwrap();
        assert_eq!(empty.sql, "1");
        assert!(empty.params.is_empty());
        let _: Value = serde_json::to_value(&empty).unwrap();
    }
}
