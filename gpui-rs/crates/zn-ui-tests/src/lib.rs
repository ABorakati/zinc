//! Rust-native GPUI UI test harness and reusable fixture builders for Zinc (`gpui-rs`).
//!
//! # GPUI Headless Execution & `test-support` Note
//! `gpui 0.2.2`'s `test-support` feature (`TestAppContext` / `VisualTestContext` / `#[gpui::test]`)
//! transitively enables `gpui_util/test-support` -> `git2`, which is not present in the offline
//! workspace lockfile. Instead, this harness drives GPUI's built-in `gpui::Application::headless()`
//! runtime — which requires zero extra crates, builds 100% `--offline`, and gives tests a genuine
//! `&mut gpui::App` capable of constructing and driving real `Entity<AppState>`, `SidebarView`,
//! `ItemsPaneView`, `ItemPaneView`, `ReaderView`, `SettingsView`, `OverlayHostView`, and
//! `TopBarView` entities with real observers, subscriptions, and globals (`ThemeTokens`).
//!
//! All disk-backed fixtures live in isolated temporary directories and isolate `ZN_COLLECTION_STYLE`,
//! `ZN_READ_STATE`, and `APPDATA` so tests NEVER touch `data/library.sqlite` or the user's real
//! desktop config directory.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use gpui::{App, AppContext as _, Entity};
use serde_json::{Map, Value, json};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::{
    collections::{CreateCollectionOptions, add_items_to_collection, create_collection},
    items::{CreateItemOptions, add_related, create_item},
    rusqlite_backend::RusqliteBackend,
    tags::{add_tags, set_tag_colors},
};
use zn_search::{
    search::fts::rebuild_search_index,
    searches::store::{SystemClock, create_saved_search},
};
use zn_ui_chrome::{OverlayHostView, SidebarView, TopBarView};
use zn_ui_itempane::ItemPaneView;
use zn_ui_list::ItemsPaneView;
use zn_ui_reader::ReaderView;
use zn_ui_settings::SettingsView;
use zn_ui_state::AppState;
use zn_ui_theme::ThemeTokens;

static FIXTURE_SEQ: AtomicU64 = AtomicU64::new(1);
static GPUI_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Well-known keys seeded by [`TempLibraryFixture::seeded`].
pub mod seed_keys {
    pub const COL_CLINICAL: &str = "COL00001";
    pub const COL_META: &str = "COL00002";
    pub const COL_SYSTEMS: &str = "COL00003";
    pub const COL_RTL: &str = "COL00004";

    pub const ITEM_LANCET: &str = "ITEM0001";
    pub const ITEM_NEJM: &str = "ITEM0002";
    pub const ITEM_GPU: &str = "ITEM0003";
    pub const ITEM_ARABIC: &str = "ITEM0004";
    pub const ITEM_HEBREW: &str = "ITEM0005";
    pub const ITEM_FUZZY_SPRING: &str = "ITEM0006";
    pub const ITEM_FUZZY_CIRCA: &str = "ITEM0007";
    pub const ITEM_DUP_COPY: &str = "ITEM0008";

    pub const ATT_LANCET_PDF: &str = "ATT00001";
    pub const ATT_ARABIC_PDF: &str = "ATT00004";
    pub const NOTE_RICH_V9: &str = "NOTE0001";
}

/// Locate the repository's checked-in sample PDF (`gpui-rs/assets/demo-article.pdf`), if present.
pub fn find_repo_demo_pdf() -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let gpui_rs_root = manifest_dir.parent()?.parent()?;
    let mut candidates = vec![gpui_rs_root.join("assets").join("demo-article.pdf")];
    if let Some(repo_root) = gpui_rs_root.parent() {
        candidates.push(repo_root.join("gpui-ui").join("web").join("demo-article.pdf"));
        candidates.push(
            repo_root
                .join("vendor")
                .join("reader")
                .join("demo")
                .join("pdf")
                .join("demo.pdf"),
        );
        candidates.push(
            repo_root
                .join("core")
                .join("test")
                .join("fixtures")
                .join("sample.pdf"),
        );
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Isolated temporary directory holding a throwaway SQLite database and sidecar config paths.
///
/// Automatically deletes the temporary directory on `Drop`. Never touches `data/library.sqlite`
/// or the user's real `%APPDATA%\zotero-next-gpui` directory.
pub struct TempLibraryFixture {
    pub dir: PathBuf,
    pub db_path: PathBuf,
    pub collection_style_path: PathBuf,
    pub read_state_path: PathBuf,
    pub attachments_dir: PathBuf,
    pub appdata_dir: PathBuf,
}

impl TempLibraryFixture {
    /// Allocate an empty, migrated throwaway SQLite library in a unique temp directory.
    pub fn empty(label: &str) -> Result<Self> {
        let seq = FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let safe_label: String = label
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let dir = std::env::temp_dir().join(format!(
            "zn-ui-tests-{safe_label}-{}-{seq}-{nanos}",
            std::process::id()
        ));
        let attachments_dir = dir.join("attachments");
        let appdata_dir = dir.join("appdata");
        fs::create_dir_all(&attachments_dir)?;
        fs::create_dir_all(&appdata_dir)?;

        let db_path = dir.join("library.sqlite");
        let collection_style_path = dir.join("collection-style.json");
        let read_state_path = dir.join("read-state.json");

        // Initialize and migrate the empty DB so callers can immediately query or open AppState.
        let db = RusqliteBackend::open_library(db_path.to_str().context("non-UTF8 db path")?)
            .map_err(|e| anyhow::anyhow!("failed to open temp library: {e}"))?;
        drop(db);

        Ok(Self {
            dir,
            db_path,
            collection_style_path,
            read_state_path,
            attachments_dir,
            appdata_dir,
        })
    }

    /// Create an isolated temp SQLite library pre-seeded with realistic multilingual items:
    /// English academic items, Arabic & Hebrew RTL titles, fuzzy scholarly dates, PDF attachments,
    /// Zotero v9 rich HTML notes (including RTL blocks, math, table, citation, and PDF annotation
    /// back-links), nested collections, colored tags, related items, saved searches, and a duplicate.
    pub fn seeded(label: &str) -> Result<Self> {
        let fixture = Self::empty(label)?;
        let db = fixture.open_db()?;
        let demo_pdf = find_repo_demo_pdf().map(|p| p.to_string_lossy().into_owned());

        // Collections (including a nested child collection)
        create_collection(
            &db,
            "Clinical AI & Imaging",
            None,
            Some(1),
            CreateCollectionOptions {
                key: Some(seed_keys::COL_CLINICAL.into()),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        create_collection(
            &db,
            "Diagnostic Meta-Analyses",
            Some(seed_keys::COL_CLINICAL),
            Some(1),
            CreateCollectionOptions {
                key: Some(seed_keys::COL_META.into()),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        create_collection(
            &db,
            "Systems & Compilers",
            None,
            Some(1),
            CreateCollectionOptions {
                key: Some(seed_keys::COL_SYSTEMS.into()),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        create_collection(
            &db,
            "Multilingual & RTL Corpus",
            None,
            Some(1),
            CreateCollectionOptions {
                key: Some(seed_keys::COL_RTL.into()),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;

        let _ = set_tag_colors(
            &db,
            &json!([
                { "name": "Key Paper", "color": "#2B5FA8", "position": 0 },
                { "name": "Methodology", "color": "#1F7A62", "position": 1 },
                { "name": "Review", "color": "#B76A12", "position": 2 },
                { "name": "RTL", "color": "#6A4FC8", "position": 3 }
            ]),
        );

        let items: Vec<(&str, Value, Vec<&str>, Option<&str>, Option<&str>)> = vec![
            (
                seed_keys::ITEM_LANCET,
                json!({
                    "itemType": "journalArticle",
                    "title": "Diagnostic accuracy of foundation models in multi-centre radiology workflows",
                    "creators": [
                        { "creatorType": "author", "firstName": "Aditya", "lastName": "Borakati" },
                        { "creatorType": "author", "firstName": "Elena", "lastName": "Vance" }
                    ],
                    "publicationTitle": "The Lancet Digital Health",
                    "volume": "8",
                    "issue": "4",
                    "pages": "e214-e228",
                    "date": "2026-04-12",
                    "DOI": "10.1016/S2589-7500(26)00042-1",
                    "abstractNote": "Prospective multi-centre evaluation of radiology foundation models across 42 hospitals with site-level calibration.",
                    "language": "en",
                    "extra": "Citation Key: borakati2026foundation"
                }),
                vec!["Starred", "Key Paper", "Methodology", "Review"],
                Some(seed_keys::COL_CLINICAL),
                Some(seed_keys::ATT_LANCET_PDF),
            ),
            (
                seed_keys::ITEM_NEJM,
                json!({
                    "itemType": "journalArticle",
                    "title": "Enhanced recovery after surgery protocols in hepatobiliary transplantation",
                    "creators": [
                        { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                        { "creatorType": "author", "firstName": "Alan B", "lastName": "Jones" }
                    ],
                    "publicationTitle": "New England Journal of Medicine",
                    "volume": "394",
                    "issue": "9",
                    "pages": "812-826",
                    "date": "2026-02-26",
                    "DOI": "10.1056/NEJMoa2511092",
                    "abstractNote": "Standardised perioperative pathways reduce length of stay following major hepatic resection.",
                    "language": "en",
                    "extra": "Citation Key: smith2026enhanced"
                }),
                vec!["Key Paper", "Review", "LegacyTag"],
                Some(seed_keys::COL_META),
                None,
            ),
            (
                seed_keys::ITEM_GPU,
                json!({
                    "itemType": "conferencePaper",
                    "title": "Sub-millisecond retained-mode GPU layout and text shaping",
                    "creators": [
                        { "creatorType": "author", "firstName": "Nathan", "lastName": "Sobo" },
                        { "creatorType": "author", "firstName": "Antonio", "lastName": "Scandurra" }
                    ],
                    "proceedingsTitle": "Proceedings of ACM UIST",
                    "publicationTitle": "Proceedings of ACM UIST",
                    "pages": "142-156",
                    "date": "2025-10-14",
                    "DOI": "10.1145/3654777.3676388",
                    "abstractNote": "Hybrid immediate- and retained-mode GPU UI architecture delivering deterministic 120 Hz pacing.",
                    "language": "en",
                    "extra": "Citation Key: sobo2025gpu"
                }),
                vec!["Starred", "Methodology"],
                Some(seed_keys::COL_SYSTEMS),
                None,
            ),
            (
                seed_keys::ITEM_ARABIC,
                json!({
                    "itemType": "journalArticle",
                    "title": "دقة النماذج التأسيسية في التصوير الشعاعي السريري",
                    "creators": [
                        { "creatorType": "author", "firstName": "ليلى", "lastName": "المنصور" }
                    ],
                    "publicationTitle": "المجلة العربية للطب السريري",
                    "date": "2025-06-10",
                    "DOI": "10.5555/arabic.radiology.2025",
                    "abstractNote": "دراسة سريرية متعددة المراكز لتقييم دقة التشخيص الشعاعي بالذكاء الاصطناعي.",
                    "language": "ar",
                    "extra": "Citation Key: almansour2025radiology"
                }),
                vec!["RTL", "Key Paper"],
                Some(seed_keys::COL_RTL),
                Some(seed_keys::ATT_ARABIC_PDF),
            ),
            (
                seed_keys::ITEM_HEBREW,
                json!({
                    "itemType": "book",
                    "title": "התאוששות מואצת לאחר ניתוח כבד והשתלה",
                    "creators": [
                        { "creatorType": "author", "firstName": "נועה", "lastName": "לוי" }
                    ],
                    "publisher": "הוצאת האוניברסיטה",
                    "date": "2024-11-01",
                    "ISBN": "978-965-00-1234-5",
                    "abstractNote": "סקירה מקיפה של פרוטוקולי שיקום מהיר לאחר ניתוחי כבד.",
                    "language": "he",
                    "extra": "Citation Key: levi2024liver"
                }),
                vec!["RTL", "Review"],
                Some(seed_keys::COL_RTL),
                None,
            ),
            (
                seed_keys::ITEM_FUZZY_SPRING,
                json!({
                    "itemType": "book",
                    "title": "Bayesian Multilevel Workflows for Empirical Medicine",
                    "creators": [
                        { "creatorType": "author", "firstName": "Richard", "lastName": "McElreath" }
                    ],
                    "publisher": "CRC Press",
                    "date": "Spring 2020",
                    "ISBN": "978-0367139919",
                    "abstractNote": "Causal inference and multilevel modeling with fuzzy seasonal publication metadata.",
                    "language": "en"
                }),
                vec!["Methodology", "LegacyTag"],
                Some(seed_keys::COL_CLINICAL),
                None,
            ),
            (
                seed_keys::ITEM_FUZZY_CIRCA,
                json!({
                    "itemType": "book",
                    "title": "Historical Treatise on Anatomical Atlas Engraving",
                    "creators": [
                        { "creatorType": "author", "firstName": "Henry", "lastName": "Gray" }
                    ],
                    "publisher": "Longmans",
                    "date": "c. 1890",
                    "abstractNote": "Archival anatomical monograph with approximate circa dating.",
                    "language": "en"
                }),
                vec!["Archival"],
                None,
                None,
            ),
            (
                seed_keys::ITEM_DUP_COPY,
                json!({
                    "itemType": "journalArticle",
                    "title": "Diagnostic accuracy of foundation models in multi-centre radiology workflows",
                    "creators": [
                        { "creatorType": "author", "firstName": "Aditya", "lastName": "Borakati" }
                    ],
                    "publicationTitle": "The Lancet Digital Health",
                    "date": "2026-04-12",
                    "DOI": "10.1016/S2589-7500(26)00042-1",
                    "language": "en"
                }),
                vec!["Review"],
                Some(seed_keys::COL_CLINICAL),
                None,
            ),
        ];

        for (key, data, tags, col_opt, att_key_opt) in items {
            let map = data.as_object().cloned().unwrap_or_default();
            create_item(
                &db,
                &map,
                Some(1),
                CreateItemOptions {
                    key: Some(key.into()),
                    now_iso: None,
                },
            )
            .map_err(|e| anyhow::anyhow!("seed create_item {key}: {e}"))?;

            let tag_vec: Vec<String> = tags.into_iter().map(str::to_owned).collect();
            add_tags(&db, key, &tag_vec).map_err(|e| anyhow::anyhow!("{e}"))?;

            if let Some(ck) = col_opt {
                add_items_to_collection(&db, ck, &[key.to_owned()])
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
            }

            if let Some(att_key) = att_key_opt {
                let mut att_map = json!({
                    "itemType": "attachment",
                    "parentItem": key,
                    "title": "Full Text PDF",
                    "linkMode": "imported_file",
                    "contentType": "application/pdf"
                })
                .as_object()
                .cloned()
                .unwrap_or_default();
                if let Some(ref p) = demo_pdf {
                    att_map.insert("path".into(), json!(p));
                }
                create_item(
                    &db,
                    &att_map,
                    Some(1),
                    CreateItemOptions {
                        key: Some(att_key.into()),
                        now_iso: None,
                    },
                )
                .map_err(|e| anyhow::anyhow!("{e}"))?;
                // `create_item` does not store an attachment's file path, so record the demo PDF
                // on the attachment row itself; opening it must find a real file (there is no
                // demo-PDF fallback outside the demo library).
                if let Some(ref p) = demo_pdf {
                    db.execute(
                        "UPDATE attachments SET path = ? WHERE item_key = ?",
                        &[SqlValue::Text(p.clone()), SqlValue::Text(att_key.to_owned())],
                    )
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                }
            }
        }

        // Seed a Zotero v9 Rich Note with headings, formatting, colors, table, math, citation,
        // PDF annotation back-link, and RTL Arabic/Hebrew blocks.
        let rich_note_html = r#"<div data-schema-version="9"><h1 dir="rtl">ملخص الدراسة</h1><p>Pooled sensitivity reached <strong>0.93</strong> with <span style="background-color: #ffd400">site calibration</span> and <span style="color: #2b5fa8">key insight</span>.</p><p><span class="highlight" data-annotation="%7B%22attachmentURI%22%3A%22http%3A%2F%2Fzotero.org%2Fusers%2Flocal%2Ftest%2Fitems%2FATT00001%22%2C%22pageLabel%22%3A%222%22%2C%22position%22%3A%7B%22pageIndex%22%3A1%7D%2C%22color%22%3A%22%23ffd400%22%7D">&quot;Prospective multi-centre calibration&quot;</span> <span class="citation" data-citation="%7B%22citationItems%22%3A%5B%7B%22locator%22%3A%222%22%7D%5D%7D">(Borakati, 2026, p. 2)</span></p><table><thead><tr><th>Metric</th><th>Value</th></tr></thead><tbody><tr><td>Sensitivity</td><td>0.93</td></tr><tr><td>Specificity</td><td>0.89</td></tr></tbody></table><p>Inline <span class="math">$AUC = 0.94$</span> metric.</p><blockquote dir="rtl"><p>ציטוט בעברית מתוך המאמר</p></blockquote></div>"#;
        let note_map = json!({
            "itemType": "note",
            "parentItem": seed_keys::ITEM_LANCET,
            "note": rich_note_html
        })
        .as_object()
        .cloned()
        .unwrap_or_default();
        create_item(
            &db,
            &note_map,
            Some(1),
            CreateItemOptions {
                key: Some(seed_keys::NOTE_RICH_V9.into()),
                now_iso: None,
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;

        // Related link between ITEM_LANCET and ITEM_NEJM
        add_related(&db, seed_keys::ITEM_LANCET, &[seed_keys::ITEM_NEJM.to_owned()])
            .map_err(|e| anyhow::anyhow!("{e}"))?;

        // Seed a saved search
        create_saved_search(
            &db,
            &json!({
                "name": "Recent Key Papers",
                "conditions": [
                    { "field": "tag", "operator": "is", "value": "Key Paper" },
                    { "field": "year", "operator": "isAfter", "value": "2024" }
                ],
                "options": { "joinMode": "all" }
            }),
            &SystemClock,
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;

        let _ = rebuild_search_index(&db);
        Ok(fixture)
    }

    pub fn open_db(&self) -> Result<RusqliteBackend> {
        RusqliteBackend::open_library(self.db_path_str()?)
            .map_err(|e| anyhow::anyhow!("open temp library DB: {e}"))
    }

    pub fn db_path_str(&self) -> Result<&str> {
        self.db_path
            .to_str()
            .context("temporary DB path is not valid UTF-8")
    }
}

impl Drop for TempLibraryFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Seed `count` (e.g. 2,000+) realistic synthetic academic items across multiple years, authors,
/// venues, item types, collections, tags, and intentional duplicate pairs into an isolated
/// throwaway SQLite library for stress testing.
///
/// Uses a single SQLite write transaction for high throughput (~150 ms for 2,000 items) and
/// never touches `data/library.sqlite`.
pub fn seed_large_library(count: usize) -> Result<TempLibraryFixture> {
    let fixture = TempLibraryFixture::empty(&format!("large-{count}"))?;
    let db = fixture.open_db()?;

    let collections = [
        ("LCOL0001", "Clinical AI"),
        ("LCOL0002", "Hepatobiliary Surgery"),
        ("LCOL0003", "Systems Architecture"),
        ("LCOL0004", "Bayesian Statistics"),
        ("LCOL0005", "Document Understanding"),
        ("LCOL0006", "Multilingual NLP"),
    ];
    let tags = [
        "Key Paper",
        "Methodology",
        "Review",
        "GPU",
        "Clinical",
        "Meta-Analysis",
        "Benchmark",
        "Open-Access",
        "Starred",
        "To-Read",
    ];
    let venues = [
        "The Lancet Digital Health",
        "New England Journal of Medicine",
        "Nature Medicine",
        "BMJ",
        "JAMA Surgery",
        "IEEE TPAMI",
        "ACM UIST",
        "NeurIPS",
        "Annals of Surgery",
        "arXiv",
    ];
    let item_types = ["journalArticle", "conferencePaper", "book", "preprint"];
    let first_names = [
        "Aditya", "Elena", "Marcus", "Priya", "Jane", "Alan", "Hannah", "Nathan", "Zhiyuan",
        "Richard", "Laurenz", "Amira", "Yael", "Satoshi", "Clara", "Omar",
    ];
    let last_names = [
        "Borakati", "Vance", "Chen", "Nair", "Smith", "Jones", "Lindqvist", "Sobo", "Zhao",
        "McElreath", "Madje", "Al-Mansour", "Levi", "Takahashi", "Kowalski", "Farouk",
    ];
    let topics = [
        "foundation model calibration",
        "hepatobiliary perioperative recovery",
        "retained-mode GPU layout",
        "hierarchical Bayesian meta-analysis",
        "scholarly PDF reflow",
        "citation style language evaluation",
        "multicentre diagnostic accuracy",
        "biomedical entity disambiguation",
    ];

    db.execute_batch("BEGIN IMMEDIATE;")
        .map_err(|e| anyhow::anyhow!("BEGIN failed: {e}"))?;

    for (ck, name) in &collections {
        create_collection(
            &db,
            name,
            None,
            Some(1),
            CreateCollectionOptions {
                key: Some((*ck).to_owned()),
            },
        )
        .map_err(|e| anyhow::anyhow!("create_collection {ck}: {e}"))?;
    }

    let dup_pairs = (count / 200).clamp(2, 20);
    for i in 0..count {
        let key = format!("STR{:05}", i + 1);
        let year = 2006 + (i % 21) as i64;
        let month = 1 + (i % 12);
        let day = 1 + (i % 28);
        let item_type = item_types[i % item_types.len()];
        let venue = venues[i % venues.len()];
        let fn1 = first_names[i % first_names.len()];
        let ln1 = last_names[(i * 3) % last_names.len()];
        let fn2 = first_names[(i + 5) % first_names.len()];
        let ln2 = last_names[(i * 7 + 1) % last_names.len()];
        let topic = topics[i % topics.len()];

        // Introduce intentional duplicate pairs at the start of the corpus
        let is_dup = i >= 10 && i < 10 + dup_pairs;
        let (item_type, title, doi) = if is_dup {
            let orig = i - 10;
            (
                item_types[orig % item_types.len()],
                format!(
                    "Synthetic Study {:04}: {} in cohort {}",
                    orig + 1,
                    topics[orig % topics.len()],
                    orig % 50
                ),
                format!("10.9999/zinc.stress.{:05}", orig + 1),
            )
        } else {
            (
                item_type,
                format!("Synthetic Study {:04}: {} in cohort {}", i + 1, topic, i % 50),
                format!("10.9999/zinc.stress.{:05}", i + 1),
            )
        };

        let creators_summary = format!("{ln1} & {ln2}");
        let date_str = format!("{year}-{month:02}-{day:02}");
        let now = format!("{year}-{month:02}-{day:02}T10:00:00Z");
        let col_key = collections[i % collections.len()].0;
        let tag_a = tags[i % tags.len()];
        let tag_b = tags[(i * 3 + 2) % tags.len()];

        let mut data = Map::new();
        data.insert("key".into(), json!(key));
        data.insert("itemType".into(), json!(item_type));
        data.insert("title".into(), json!(title));
        data.insert(
            "creators".into(),
            json!([
                { "creatorType": "author", "firstName": fn1, "lastName": ln1 },
                { "creatorType": "author", "firstName": fn2, "lastName": ln2 }
            ]),
        );
        data.insert("publicationTitle".into(), json!(venue));
        data.insert("date".into(), json!(date_str));
        data.insert("DOI".into(), json!(doi));
        data.insert(
            "abstractNote".into(),
            json!(format!(
                "Synthetic benchmark study {i} evaluating {topic} with prospective validation."
            )),
        );
        data.insert("language".into(), json!("en"));
        data.insert("dateAdded".into(), json!(now));
        data.insert("dateModified".into(), json!(now));
        data.insert("tags".into(), json!([{ "tag": tag_a }, { "tag": tag_b }]));
        data.insert("collections".into(), json!([col_key]));
        data.insert("relations".into(), json!({}));
        let data_json = serde_json::to_string(&data)?;

        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
             VALUES(?, ?, NULL, ?, ?, ?, ?, ?, ?, ?, 0, 1)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(item_type.to_owned()),
                SqlValue::Text(title),
                SqlValue::Text(creators_summary),
                SqlValue::Integer(year),
                SqlValue::Text(venue.to_owned()),
                SqlValue::Text(data_json),
                SqlValue::Text(now.clone()),
                SqlValue::Text(now),
            ],
        )
        .map_err(|e| anyhow::anyhow!("bulk insert item {key}: {e}"))?;

        db.execute(
            "INSERT INTO collection_items(collection_key, item_key) VALUES(?, ?)",
            &[SqlValue::Text(col_key.to_owned()), SqlValue::Text(key.clone())],
        )
        .map_err(|e| anyhow::anyhow!("bulk insert collection_items {key}: {e}"))?;

        db.execute(
            "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
            &[SqlValue::Text(key.clone()), SqlValue::Text(tag_a.to_owned())],
        )
        .map_err(|e| anyhow::anyhow!("bulk insert tag_a {key}: {e}"))?;
        if tag_b != tag_a {
            db.execute(
                "INSERT OR IGNORE INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                &[SqlValue::Text(key), SqlValue::Text(tag_b.to_owned())],
            )
            .map_err(|e| anyhow::anyhow!("bulk insert tag_b: {e}"))?;
        }
    }

    db.execute_batch("COMMIT;")
        .map_err(|e| anyhow::anyhow!("COMMIT failed: {e}"))?;

    let _ = rebuild_search_index(&db);
    Ok(fixture)
}

/// RAII guard isolating process config environment variables under `GPUI_TEST_LOCK` so tests never
/// touch real desktop user config files, and never see each other's saved preferences (the UI tests
/// run as one program, so a preference one test saves is otherwise read by the next).
///
/// Every place the app looks for its config and data folders points inside a test folder:
/// `APPDATA` / `LOCALAPPDATA` (Windows), `XDG_CONFIG_HOME` / `XDG_DATA_HOME` (Linux) and `HOME`
/// (macOS keeps them under `~/Library/Application Support`). With a fixture that folder is the
/// fixture's, and `ZN_COLLECTION_STYLE` / `ZN_READ_STATE` point at its files. Without one, the
/// guard makes an empty scratch folder (removed on drop) and turns those two stores off, so even a
/// reader's saved page or a preference never reaches the real user folders or the next test.
pub struct EnvIsolationGuard {
    _lock: MutexGuard<'static, ()>,
    prev: Vec<(&'static str, Option<String>)>,
    scratch: Option<PathBuf>,
}

impl EnvIsolationGuard {
    pub fn enter(fixture: Option<&TempLibraryFixture>) -> Self {
        static SCRATCH_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let lock = GPUI_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (config_dir, scratch) = match fixture {
            Some(f) => (f.appdata_dir.clone(), None),
            None => {
                let seq = SCRATCH_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let dir = std::env::temp_dir()
                    .join(format!("zn-ui-test-env-{}-{seq}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).expect("create scratch config folder");
                (dir.clone(), Some(dir))
            }
        };
        let mut set: Vec<(&'static str, std::ffi::OsString)> = Vec::new();
        for var in ["APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
            set.push((var, config_dir.clone().into_os_string()));
        }
        if cfg!(target_os = "macos") {
            set.push(("HOME", config_dir.into_os_string()));
        }
        match fixture {
            Some(f) => {
                set.push(("ZN_COLLECTION_STYLE", f.collection_style_path.clone().into_os_string()));
                set.push(("ZN_READ_STATE", f.read_state_path.clone().into_os_string()));
            }
            None => {
                set.push(("ZN_COLLECTION_STYLE", "off".into()));
                set.push(("ZN_READ_STATE", "off".into()));
            }
        }
        let prev = set.iter().map(|(k, _)| (*k, std::env::var(k).ok())).collect();
        // SAFETY: Protected by `GPUI_TEST_LOCK`; no other test thread mutates these env vars while held.
        unsafe {
            for (k, v) in &set {
                std::env::set_var(k, v);
            }
        }
        Self { _lock: lock, prev, scratch }
    }
}

impl Drop for EnvIsolationGuard {
    fn drop(&mut self) {
        // SAFETY: Protected by `GPUI_TEST_LOCK` until after this drop completes.
        unsafe {
            for (k, v) in &self.prev {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
        if let Some(dir) = self.scratch.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Quit from a task on the running event loop. On Linux the loop clears its stop flag when it
/// starts, so a quit requested during start-up is lost and the test hangs.
fn quit_once_running(cx: &mut App) {
    cx.spawn(async move |cx| cx.update(|cx| cx.quit())).detach();
}

/// Run a test body inside a real headless GPUI `Application` (`gpui::Application::headless()`),
/// serialized via [`EnvIsolationGuard`] so Windows OLE / DirectWrite / message-window teardown
/// and isolated config environment variables are 100% deterministic and zero-flake.
///
/// Any panic inside `f` is propagated back to the test thread cleanly after shutting down GPUI.
pub fn run_headless_gpui<R: Send + 'static>(
    f: impl FnOnce(&mut App) -> R + Send + 'static,
) -> R {
    let _guard = EnvIsolationGuard::enter(None);
    let slot: Arc<Mutex<Option<std::thread::Result<R>>>> = Arc::new(Mutex::new(None));
    let slot_inner = Arc::clone(&slot);

    gpui_platform::headless().run(move |cx: &mut App| {
        cx.set_global(ThemeTokens::default());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(cx)));
        *slot_inner.lock().unwrap() = Some(outcome);
        quit_once_running(cx);
    });

    let outcome = slot
        .lock()
        .unwrap()
        .take()
        .expect("headless GPUI callback did not execute");
    match outcome {
        Ok(val) => val,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// Run a test body inside a real headless GPUI `Application` with an isolated
/// [`TempLibraryFixture`], configuring `APPDATA`, `ZN_COLLECTION_STYLE`, and `ZN_READ_STATE`
/// to point inside `fixture.dir` for the duration of the test and cleaning up automatically.
pub fn run_headless_gpui_with_fixture<R: Send + 'static>(
    fixture: TempLibraryFixture,
    f: impl FnOnce(&TempLibraryFixture, &mut App) -> R + Send + 'static,
) -> R {
    let _guard = EnvIsolationGuard::enter(Some(&fixture));
    let slot: Arc<Mutex<Option<std::thread::Result<R>>>> = Arc::new(Mutex::new(None));
    let slot_inner = Arc::clone(&slot);

    gpui_platform::headless().run(move |cx: &mut App| {
        cx.set_global(ThemeTokens::default());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&fixture, cx)));
        *slot_inner.lock().unwrap() = Some(outcome);
        quit_once_running(cx);
    });

    let outcome = slot
        .lock()
        .unwrap()
        .take()
        .expect("headless GPUI callback did not execute");
    match outcome {
        Ok(val) => val,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// Mounted set of real Zinc GPUI views sharing a single `Entity<AppState>` inside a headless GPUI
/// application.
pub struct ZnTestHarness {
    pub state: Entity<AppState>,
    pub top_bar: Entity<TopBarView>,
    pub sidebar: Entity<SidebarView>,
    pub items_pane: Entity<ItemsPaneView>,
    pub item_pane: Entity<ItemPaneView>,
    pub settings: Entity<SettingsView>,
    pub overlays: Entity<OverlayHostView>,
}

impl ZnTestHarness {
    /// Mount all core GPUI views backed by the built-in in-memory demo library.
    pub fn demo(cx: &mut App) -> Result<Self> {
        let app_state = AppState::open(None, true)?;
        Ok(Self::from_app_state(app_state, cx))
    }

    /// Mount all core GPUI views backed by an isolated [`TempLibraryFixture`] SQLite database.
    pub fn from_fixture(fixture: &TempLibraryFixture, cx: &mut App) -> Result<Self> {
        let app_state = AppState::open(Some(fixture.db_path_str()?.to_owned()), false)?;
        Ok(Self::from_app_state(app_state, cx))
    }

    fn from_app_state(app_state: AppState, cx: &mut App) -> Self {
        let tokens = app_state.build_theme_tokens();
        cx.set_global(tokens);

        let state = cx.new(|_| app_state);
        let top_bar = cx.new(|cx| TopBarView::new(state.clone(), cx));
        let sidebar = cx.new(|cx| SidebarView::new(state.clone(), cx));
        let items_pane = cx.new(|cx| ItemsPaneView::new(state.clone(), cx));
        let item_pane = cx.new(|cx| ItemPaneView::new(state.clone(), cx));
        let settings = cx.new(|cx| SettingsView::new(state.clone(), cx));
        let overlays = cx.new(|cx| OverlayHostView::new(state.clone(), cx));

        Self {
            state,
            top_bar,
            sidebar,
            items_pane,
            item_pane,
            settings,
            overlays,
        }
    }

    /// Mount a real [`ReaderView`] bound to this harness's `AppState`.
    pub fn mount_reader(
        &self,
        att_key: impl Into<String>,
        title: impl Into<String>,
        file_path: Option<String>,
        cx: &mut App,
    ) -> Entity<ReaderView> {
        let att_key = att_key.into();
        let title = title.into();
        let state = self.state.clone();
        cx.new(|cx| ReaderView::new(att_key, title, file_path, state, cx))
    }
}
