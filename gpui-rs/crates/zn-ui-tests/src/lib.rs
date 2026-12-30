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
//! Libraries and environment isolation come from `zn-test-fixtures`.

pub mod prop_shrink;

use std::sync::{Arc, Mutex};

use anyhow::Result;
use gpui::{App, AppContext as _, Entity};
use serde_json::{Map, json};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_db::db::collections::{CreateCollectionOptions, create_collection};
use zn_search::search::fts::rebuild_search_index;
use zn_ui_chrome::{OverlayHostView, SidebarView, TopBarView};
use zn_ui_itempane::ItemPaneView;
use zn_ui_list::ItemsPaneView;
use zn_ui_reader::ReaderView;
use zn_ui_settings::SettingsView;
use zn_ui_state::AppState;
use zn_ui_theme::ThemeTokens;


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
        "David", "Elena", "Marcus", "Priya", "Jane", "Alan", "Hannah", "Nathan", "Zhiyuan",
        "Richard", "Laurenz", "Amira", "Yael", "Satoshi", "Clara", "Omar",
    ];
    let last_names = [
        "Patel", "Vance", "Chen", "Nair", "Smith", "Jones", "Lindqvist", "Sobo", "Zhao",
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
/// [`TempLibraryFixture`], configuring `ZN_CONFIG_DIR`, `ZN_DATA_DIR`, `ZN_COLLECTION_STYLE`, and `ZN_READ_STATE`
/// to point inside `fixture.dir` for the duration of the test and cleaning up automatically.
pub fn run_headless_gpui_with_fixture<R: Send + 'static>(
    fixture: TempLibraryFixture,
    f: impl FnOnce(&TempLibraryFixture, &mut App) -> R + Send + 'static,
) -> R {
    let _guard = EnvIsolationGuard::enter(Some(&fixture));
    let slot: Arc<Mutex<Option<std::thread::Result<R>>>> = Arc::new(Mutex::new(None));
    let slot_inner = Arc::clone(&slot);
    // The folder is removed when the last handle goes. The caller's handle outlives `run`, which
    // drops the app (and with it the open database); a handle that only the callback held would
    // be dropped while the app still has the database open, which Windows refuses to remove.
    let fixture = Arc::new(fixture);
    let fixture_inner = Arc::clone(&fixture);

    gpui_platform::headless().run(move |cx: &mut App| {
        cx.set_global(ThemeTokens::default());
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&fixture_inner, cx)));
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
