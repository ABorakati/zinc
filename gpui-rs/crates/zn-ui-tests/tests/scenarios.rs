//! Comprehensive End-to-End Scenario Suite for Zinc (`gpui-rs`).
//!
//! Covers all 6 core subsystem suites ported from `gpui-ui/test/ui/`:
//! 1. Library, Filtering, Sorting & Grouping (plus star, read-state persistence, trash lifecycle)
//! 2. Collections Customization, Saved Searches & Tags
//! 3. ItemPane, Creators, Fuzzy Dates & Zotero v9 Rich Notes (including RTL Arabic/Hebrew)
//! 4. PDF Reader, Search, Academic Overlays & Continuous Reading View
//! 5. WebViews, Citations, Translators & RTL/Bidi
//! 6. Large-Library Stress Test (2,000 items)

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use gpui::TestAppContext;
use serde_json::{json, Value};
use zn_cite_runtime::{parse_zotero_styles_index, search_repo_styles, search_styles, CiteRuntime};
use zn_cite_format::{CiteOutputFormat, CiteRuntimeEngine};
use zn_db::db::items::{
    add_related, get_item_detail, list_item_groups, list_items, remove_related, ListOptions,
};
use zn_richtext::html::{parse_note, serialize_note};
use zn_richtext::model::{BlockKind, InlineKind};
use zn_services::detect_duplicate_sets;
use zn_ui_itempane::rich_note::is_rich_zotero_html;
use zn_ui_reader::{
    ink_and_area::{default_area_export_filename, sanitize_export_filename},
    place_floating_card,
    reading_view::{build_structured_blocks, extract_inline_citations},
    references_engine::{extract_figures_from_pdf, extract_references_from_pdf},
    DocumentIntelligence, NormalizedRect, PdfDocumentData, ReflowBlock, TextWord,
};
use zn_ui_state::{
    backend::{load_read_keys_from, save_read_keys_atomic},
    build_collection_rows, evaluate_saved_search, CollectionGroupKey, CollectionListRow,
    CollectionSortKey, CollectionStyleStore, GroupBy, LibraryView, QuickSearchMode,
    SavedSearchCondition, SavedSearchDef, SortDir, SortLevel, COLLECTION_ICONS, COLLECTION_PALETTE,
};
use zn_test_fixtures::{find_repo_demo_pdf, seed_keys, TempLibraryFixture};
use zn_ui_tests::{seed_large_library, ZnTestHarness};
use zn_ui_theme::bidi::{
    base_dir, bidi_isolate, block_align, block_dir, field_direction, is_rtl, safe_truncate_chars,
    BlockAlign, Dir, FieldDir,
};
use zn_ui_webview::{
    build_web_tab_url, is_web_tab_content_type, percent_encode_query_value, WebTabKind,
};
use zn_wasm_runtime::{
    is_safe_public_url, run_web_translator_source, PluginUiNode, PluginUiTree, TranslatorCatalog,
};

// =================================================================================================
// 1. Library, Filtering, Sorting & Grouping
// =================================================================================================

#[gpui::test]
fn scenario_1_library_grouping_multilevel_sort_and_quick_search_modes(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("s1-lib").expect("seed fixture");

    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        // First verify demo library opens cleanly
        let demo = ZnTestHarness::demo(cx).expect("open demo library");
        assert_eq!(demo.state.read(cx).items.len(), 6);
        assert!(demo.state.read(cx).is_demo);

        // Now drive the isolated temp SQLite library
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open temp sqlite library");
        assert!(!h.state.read(cx).is_demo);
        assert_eq!(h.state.read(cx).items.len(), 8);

        // Verify all 4 requested grouping modes: Year, ItemType, Publication, None
        for group_by in [
            GroupBy::Year,
            GroupBy::ItemType,
            GroupBy::Publication,
            GroupBy::None,
        ] {
            h.state.update(cx, |st, cx| st.set_group_by(group_by, cx));
            let st = h.state.read(cx);
            assert_eq!(st.group_by, group_by);
            if group_by == GroupBy::None {
                assert!(st.groups.is_empty(), "GroupBy::None must clear groups");
            } else {
                assert!(
                    !st.groups.is_empty(),
                    "GroupBy::{group_by:?} must produce non-empty groups"
                );
            }
        }

        // Verify multi-level sort: year desc, then title asc
        h.state.update(cx, |st, cx| {
            st.sort_levels = vec![
                SortLevel {
                    key: "year".into(),
                    dir: SortDir::Desc,
                },
                SortLevel {
                    key: "title".into(),
                    dir: SortDir::Asc,
                },
            ];
            st.reload_items_sync();
            cx.notify();
        });
        {
            let st = h.state.read(cx);
            let y2026: Vec<&str> = st
                .items
                .iter()
                .filter(|it| it.year == Some(2026))
                .map(|it| it.title.as_str())
                .collect();
            assert_eq!(y2026.len(), 3, "expected 3 items from 2026");
            assert!(
                y2026[0].starts_with("Diagnostic") && y2026[2].starts_with("Enhanced"),
                "within 2026, titles should sort ascending: {y2026:?}"
            );
            // Verify overall non-increasing year order for dated items
            let years: Vec<i64> = st.items.iter().filter_map(|it| it.year).collect();
            for w in years.windows(2) {
                assert!(w[0] >= w[1], "expected year desc ordering, got {years:?}");
            }
        }

        // Quick search across all 4 modes: TitleCreatorYear, Fields, Everything, Fulltext
        h.state.update(cx, |st, cx| {
            st.set_qmode(QuickSearchMode::TitleCreatorYear, cx);
            st.set_filter_query("Patel".into(), cx);
        });
        assert!(
            h.state.read(cx).items.len() >= 2
                && h.state
                    .read(cx)
                    .items
                    .iter()
                    .any(|it| it.key == seed_keys::ITEM_LANCET)
        );

        // `Fields` matches abstract/DOI/tags not in title/creator/year
        h.state.update(cx, |st, cx| {
            st.set_qmode(QuickSearchMode::Fields, cx);
            st.set_filter_query("10.1056/NEJMoa2511092".into(), cx);
        });
        assert_eq!(h.state.read(cx).items.len(), 1);
        assert_eq!(h.state.read(cx).items[0].key, seed_keys::ITEM_NEJM);

        // `Everything` matches child note text as well
        h.state.update(cx, |st, cx| {
            st.set_qmode(QuickSearchMode::Everything, cx);
            st.set_filter_query("hepatobiliary".into(), cx);
        });
        assert!(h
            .state
            .read(cx)
            .items
            .iter()
            .any(|it| it.key == seed_keys::ITEM_NEJM));

        // `Fulltext` runs FTS5 search and populates `fulltext_hits`
        h.state.update(cx, |st, cx| {
            st.set_qmode(QuickSearchMode::Fulltext, cx);
            st.set_filter_query("calibration".into(), cx);
        });
        {
            let st = h.state.read(cx);
            assert!(
                st.fulltext_total >= 1 && !st.fulltext_hits.is_empty(),
                "expected Fulltext FTS5 hits for 'calibration'"
            );
        }

        // Clear search
        h.state.update(cx, |st, cx| {
            st.set_qmode(QuickSearchMode::TitleCreatorYear, cx);
            st.set_filter_query(String::new(), cx);
        });
        assert_eq!(h.state.read(cx).items.len(), 8);
    });
}

#[gpui::test]
fn scenario_1_star_read_state_atomic_persistence_and_trash_lifecycle(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("s1-star-trash").expect("seed fixture");
    let read_state_file = fixture.read_state_path.clone();

    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");

        // Star / Unstar toggles the "Starred" tag cleanly
        let target = seed_keys::ITEM_NEJM.to_owned();
        let has_star = |cx: &gpui::App| -> bool {
            h.state
                .read(cx)
                .items
                .iter()
                .find(|i| i.key == target)
                .and_then(|i| i.tags.as_ref())
                .is_some_and(|tags| tags.iter().any(|t| t.tag == "Starred"))
        };
        assert!(!has_star(cx));
        h.state.update(cx, |st, cx| st.toggle_star(&target, cx));
        assert!(has_star(cx), "toggle_star should add Starred tag");
        h.state.update(cx, |st, cx| st.toggle_star(&target, cx));
        assert!(
            !has_star(cx),
            "second toggle_star should remove Starred tag"
        );

        // Mark read / unread + verify atomic `read-state.json` persistence on disk
        h.state.update(cx, |st, cx| {
            st.mark_read(seed_keys::ITEM_LANCET, true, cx);
            st.mark_read(seed_keys::ITEM_NEJM, true, cx);
        });
        assert!(
            read_state_file.is_file(),
            "read-state.json should be written atomically"
        );
        let loaded = load_read_keys_from(&read_state_file);
        assert!(loaded.contains(seed_keys::ITEM_LANCET));
        assert!(loaded.contains(seed_keys::ITEM_NEJM));

        // Mark unread and verify atomic update
        h.state.update(cx, |st, cx| {
            st.mark_read(seed_keys::ITEM_NEJM, false, cx);
        });
        let loaded_after = load_read_keys_from(&read_state_file);
        assert!(loaded_after.contains(seed_keys::ITEM_LANCET));
        assert!(!loaded_after.contains(seed_keys::ITEM_NEJM));

        // Also test standalone atomic save/load round-trip
        let extra_path = fixture.dir.join("custom-read-state.json");
        let mut set = HashSet::new();
        set.insert("AAA11111".to_owned());
        set.insert("BBB22222".to_owned());
        save_read_keys_atomic(&extra_path, &set).expect("atomic save succeeds");
        assert_eq!(load_read_keys_from(&extra_path), set);

        // Move to trash -> verify gone from MyLibrary and visible in Trash
        let trash_key = seed_keys::ITEM_FUZZY_CIRCA.to_owned();
        let before_count = h.state.read(cx).items.len();
        h.state.update(cx, |st, cx| {
            st.set_items_deleted(&[trash_key.clone()], true, cx);
        });
        assert_eq!(h.state.read(cx).items.len(), before_count - 1);

        h.state
            .update(cx, |st, cx| st.set_view(LibraryView::Trash, cx));
        assert_eq!(h.state.read(cx).items.len(), 1);
        assert_eq!(h.state.read(cx).items[0].key, trash_key);

        // Restore from trash -> disappears from Trash, returns to MyLibrary
        h.state.update(cx, |st, cx| {
            st.set_items_deleted(&[trash_key.clone()], false, cx);
        });
        assert!(h.state.read(cx).items.is_empty());
        h.state
            .update(cx, |st, cx| st.set_view(LibraryView::MyLibrary, cx));
        assert_eq!(h.state.read(cx).items.len(), before_count);

        // Move back to trash and Empty Trash permanently
        h.state.update(cx, |st, cx| {
            st.set_items_deleted(&[trash_key.clone()], true, cx);
            st.set_view(LibraryView::Trash, cx);
            st.empty_trash(cx);
        });
        assert!(h.state.read(cx).items.is_empty());
        assert!(
            get_item_detail(h.state.read(cx).db(), &trash_key)
                .expect("db query")
                .is_none(),
            "empty_trash must permanently erase trashed items"
        );
    });
}

// =================================================================================================
// 2. Collections Customization, Saved Searches & Tags
// =================================================================================================

#[gpui::test]
fn scenario_2_collections_customization_sections_sort_group_and_reparent_cycle_guard(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::seeded("s2-cols").expect("seed fixture");
    let style_path = fixture.collection_style_path.clone();

    // Verify palette & 24 Lucide icons catalog sizes first
    assert_eq!(COLLECTION_PALETTE.len(), 8);
    assert_eq!(COLLECTION_ICONS.len(), 24);

    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");

        // Pin two collections in specific order, set custom color & Lucide icon, create/rename/delete sections
        h.state.update(cx, |st, cx| {
            st.toggle_pin_collection(seed_keys::COL_SYSTEMS, cx);
            st.toggle_pin_collection(seed_keys::COL_CLINICAL, cx);
            st.set_collection_color(seed_keys::COL_CLINICAL, Some("green"), cx);
            st.set_collection_icon(seed_keys::COL_CLINICAL, Some("microscope"), cx);
            st.set_collection_color(seed_keys::COL_RTL, Some("violet"), cx);
            st.set_collection_icon(seed_keys::COL_RTL, Some("globe"), cx);
            st.create_collection_section("Active Projects", Some(seed_keys::COL_CLINICAL), cx);
            st.create_collection_section("Archive", Some(seed_keys::COL_SYSTEMS), cx);
            st.set_collection_sort(CollectionSortKey::NameDesc, cx);
            st.set_collection_group(CollectionGroupKey::Section, cx);
        });

        // Verify collection-style.json persisted to disk and round-trips identically
        assert!(
            style_path.is_file(),
            "collection-style.json should exist on disk"
        );
        let reloaded = CollectionStyleStore::load(Some(style_path.clone()));
        assert_eq!(
            reloaded.pins,
            vec![
                seed_keys::COL_SYSTEMS.to_owned(),
                seed_keys::COL_CLINICAL.to_owned()
            ]
        );
        assert_eq!(
            reloaded.style_of(seed_keys::COL_CLINICAL).color.as_deref(),
            Some("green")
        );
        assert_eq!(
            reloaded.style_of(seed_keys::COL_CLINICAL).icon.as_deref(),
            Some("microscope")
        );
        assert_eq!(
            reloaded
                .style_of(seed_keys::COL_CLINICAL)
                .section
                .as_deref(),
            Some("Active Projects")
        );
        assert_eq!(reloaded.sort, CollectionSortKey::NameDesc);
        assert_eq!(reloaded.group, CollectionGroupKey::Section);

        // Verify build_collection_rows renders Pinned subsection + Section headers
        {
            let st = h.state.read(cx);
            let rows = build_collection_rows(
                &st.collections,
                &st.collection_styles,
                &st.expanded_collections,
            );
            let has_pinned = rows.iter().any(|r| {
                matches!(r, CollectionListRow::Header(hdr) if hdr.label == "Pinned" && hdr.count == 2)
            });
            let has_section = rows.iter().any(
                |r| matches!(r, CollectionListRow::Header(hdr) if hdr.label == "Active Projects"),
            );
            assert!(has_pinned, "expected Pinned subsection header with 2 items");
            assert!(has_section, "expected Active Projects section header");
        }

        // Rename section, then delete section, and unpin a collection
        h.state.update(cx, |st, cx| {
            st.rename_collection_section("Active Projects", "Manuscripts 2026", cx);
            st.delete_collection_section("Archive", cx);
            st.toggle_pin_collection(seed_keys::COL_SYSTEMS, cx);
            st.set_collection_group(CollectionGroupKey::Colour, cx);
        });
        let reloaded2 = CollectionStyleStore::load(Some(style_path.clone()));
        assert_eq!(reloaded2.pins, vec![seed_keys::COL_CLINICAL.to_owned()]);
        assert_eq!(
            reloaded2
                .style_of(seed_keys::COL_CLINICAL)
                .section
                .as_deref(),
            Some("Manuscripts 2026")
        );
        assert!(reloaded2.style_of(seed_keys::COL_SYSTEMS).section.is_none());
        assert_eq!(reloaded2.group, CollectionGroupKey::Colour);

        // Cycle guard on reparent: COL_META is a child of COL_CLINICAL.
        // Attempting to reparent COL_CLINICAL under its own child COL_META must be rejected!
        h.state.update(cx, |st, cx| {
            st.reparent_collection(seed_keys::COL_CLINICAL, Some(seed_keys::COL_META), cx);
        });
        {
            let st = h.state.read(cx);
            let clinical = st
                .collections
                .iter()
                .find(|c| c.key == seed_keys::COL_CLINICAL)
                .expect("COL_CLINICAL exists");
            assert!(
                clinical.parent_key.is_none(),
                "cycle guard must prevent reparenting collection under its descendant"
            );
        }

        // Valid reparent: move COL_RTL under COL_SYSTEMS, then back to top level
        h.state.update(cx, |st, cx| {
            st.reparent_collection(seed_keys::COL_RTL, Some(seed_keys::COL_SYSTEMS), cx);
        });
        assert_eq!(
            h.state
                .read(cx)
                .collections
                .iter()
                .find(|c| c.key == seed_keys::COL_RTL)
                .and_then(|c| c.parent_key.as_deref()),
            Some(seed_keys::COL_SYSTEMS)
        );
        h.state.update(cx, |st, cx| {
            st.reparent_collection(seed_keys::COL_RTL, None, cx);
        });
        assert!(h
            .state
            .read(cx)
            .collections
            .iter()
            .find(|c| c.key == seed_keys::COL_RTL)
            .and_then(|c| c.parent_key.as_deref())
            .is_none());
    });
}

#[gpui::test]
fn scenario_2_saved_searches_all_operators_live_edit_and_tags_reveal(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("s2-search-tags").expect("seed fixture");

    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");

        // Exercise Saved Search operators directly (`contains`, `doesNotContain`, `is`, `isNot`,
        // `startsWith`, `greaterThan`, `lessThan`) with both `match_all = true` (All) and `false` (Any)
        let all_items = h.state.read(cx).items.clone();
        let all_def = SavedSearchDef {
            key: "TESTALL".into(),
            name: "All Ops".into(),
            match_all: true,
            options: zn_ui_state::SavedSearchOptions::default(),
            conditions: vec![
                SavedSearchCondition {
                    field: "title".into(),
                    operator: "contains".into(),
                    value: "foundation".into(),
                },
                SavedSearchCondition {
                    field: "title".into(),
                    operator: "doesNotContain".into(),
                    value: "hepatobiliary".into(),
                },
                SavedSearchCondition {
                    field: "itemType".into(),
                    operator: "is".into(),
                    value: "journalArticle".into(),
                },
                SavedSearchCondition {
                    field: "itemType".into(),
                    operator: "isNot".into(),
                    value: "book".into(),
                },
                SavedSearchCondition {
                    field: "title".into(),
                    operator: "startsWith".into(),
                    value: "Diagnostic".into(),
                },
                SavedSearchCondition {
                    field: "year".into(),
                    operator: "greaterThan".into(),
                    value: "2024".into(),
                },
                SavedSearchCondition {
                    field: "year".into(),
                    operator: "lessThan".into(),
                    value: "2027".into(),
                },
            ],
        };
        let matched_all = evaluate_saved_search(&all_def, &all_items);
        assert_eq!(matched_all.len(), 2, "Lancet + dup match all 7 conditions");

        let any_def = SavedSearchDef {
            key: "TESTANY".into(),
            name: "Any Ops".into(),
            match_all: false,
            options: zn_ui_state::SavedSearchOptions::default(),
            conditions: vec![
                SavedSearchCondition {
                    field: "tag".into(),
                    operator: "is".into(),
                    value: "RTL".into(),
                },
                SavedSearchCondition {
                    field: "itemType".into(),
                    operator: "is".into(),
                    value: "conferencePaper".into(),
                },
            ],
        };
        let matched_any = evaluate_saved_search(&any_def, &all_items);
        assert_eq!(
            matched_any.len(),
            3,
            "Arabic + Hebrew + GPU conference paper"
        );

        // Create a live Saved Search, activate it, then edit it while active -> items refresh immediately!
        h.state.update(cx, |st, cx| {
            st.save_saved_search(
                None,
                "Active Filter Search",
                true,
                vec![SavedSearchCondition {
                    field: "tag".into(),
                    operator: "is".into(),
                    value: "RTL".into(),
                }],
                cx,
            );
        });
        let ss_key = h
            .state
            .read(cx)
            .saved_searches
            .iter()
            .find(|s| s.name == "Active Filter Search")
            .expect("saved search created")
            .key
            .clone();

        h.state.update(cx, |st, cx| {
            st.set_view(LibraryView::SavedSearch(ss_key.clone()), cx);
        });
        assert_eq!(
            h.state.read(cx).items.len(),
            2,
            "initially matches 2 RTL items"
        );

        // Edit the active Saved Search to match books only -> active view updates immediately
        h.state.update(cx, |st, cx| {
            st.save_saved_search(
                Some(&ss_key),
                "Active Filter Search",
                true,
                vec![SavedSearchCondition {
                    field: "itemType".into(),
                    operator: "is".into(),
                    value: "book".into(),
                }],
                cx,
            );
        });
        {
            let st = h.state.read(cx);
            assert_eq!(st.view, LibraryView::SavedSearch(ss_key.clone()));
            assert_eq!(
                st.items.len(),
                3,
                "edited active saved search refreshes immediately to 3 books"
            );
            assert!(st.items.iter().all(|it| it.item_type == "book"));
        }

        // Switch back to MyLibrary for Multi-Tag AND filtering, rename, merge, delete, and reveal_item
        h.state.update(cx, |st, cx| {
            st.set_view(LibraryView::MyLibrary, cx);
            st.toggle_tag_filter("Key Paper", cx);
            st.toggle_tag_filter("Methodology", cx);
        });
        {
            let st = h.state.read(cx);
            assert_eq!(st.tag_filter, vec!["Key Paper", "Methodology"]);
            assert_eq!(st.items.len(), 1, "AND tag filter matches only ITEM_LANCET");
            assert_eq!(st.items[0].key, seed_keys::ITEM_LANCET);
        }

        // `reveal_item` for an item excluded by active tag filter MUST clear the conflicting tag filter!
        let revealed = h
            .state
            .update(cx, |st, cx| st.reveal_item(seed_keys::ITEM_HEBREW, cx));
        assert!(revealed, "reveal_item must locate ITEM_HEBREW");
        {
            let st = h.state.read(cx);
            assert!(
                st.tag_filter.is_empty(),
                "reveal_item must clear conflicting tag_filter"
            );
            assert_eq!(st.primary_selected.as_deref(), Some(seed_keys::ITEM_HEBREW));
        }

        // Tag rename across all items: "LegacyTag" -> "CuratedTag"
        h.state.update(cx, |st, cx| {
            st.rename_tag("LegacyTag", "CuratedTag", cx);
        });
        {
            let st = h.state.read(cx);
            assert!(!st.tags.iter().any(|t| t.tag == "LegacyTag"));
            let curated = st
                .tags
                .iter()
                .find(|t| t.tag == "CuratedTag")
                .expect("renamed tag exists");
            assert_eq!(curated.count, 2, "both items should now carry CuratedTag");
        }

        // Tag merge: "CuratedTag" -> "Review"
        h.state.update(cx, |st, cx| {
            st.merge_tag("CuratedTag", "Review", cx);
        });
        {
            let st = h.state.read(cx);
            assert!(!st.tags.iter().any(|t| t.tag == "CuratedTag"));
            let rev = st
                .tags
                .iter()
                .find(|t| t.tag == "Review")
                .expect("Review tag exists");
            assert!(rev.count >= 4, "merged items should inherit Review tag");
        }

        // Tag delete: "Archival"
        h.state.update(cx, |st, cx| {
            st.delete_tag("Archival", cx);
        });
        assert!(!h.state.read(cx).tags.iter().any(|t| t.tag == "Archival"));
    });
}

// =================================================================================================
// 3. ItemPane, Creators, Fuzzy Dates & Zotero v9 Rich Notes
// =================================================================================================

#[gpui::test]
fn scenario_3_itempane_fields_fuzzy_dates_creators_related_and_v9_rich_notes(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::seeded("s3-itempane").expect("seed fixture");

    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");

        // 1. Inline field edits + fuzzy free-text dates ("Spring 2020", "c. 1890")
        h.state.update(cx, |st, cx| {
            st.reveal_item(seed_keys::ITEM_LANCET, cx);
            st.patch_item_field(seed_keys::ITEM_LANCET, "date", json!("Spring 2020"), cx);
        });
        assert_eq!(
            h.state
                .read(cx)
                .selected_detail
                .as_ref()
                .and_then(|d| d.data.get("date"))
                .and_then(Value::as_str),
            Some("Spring 2020")
        );

        h.state.update(cx, |st, cx| {
            st.patch_item_field(seed_keys::ITEM_LANCET, "date", json!("c. 1890"), cx);
            st.patch_item_field(
                seed_keys::ITEM_LANCET,
                "shortTitle",
                json!("Foundation Models in Radiology"),
                cx,
            );
        });
        {
            let det = h
                .state
                .read(cx)
                .selected_detail
                .as_ref()
                .expect("detail loaded");
            assert_eq!(
                det.data.get("date").and_then(Value::as_str),
                Some("c. 1890")
            );
            assert_eq!(
                det.data.get("shortTitle").and_then(Value::as_str),
                Some("Foundation Models in Radiology")
            );
        }

        // 2. Creator add -> role cycle -> remove
        let mut creators = h
            .state
            .read(cx)
            .selected_detail
            .as_ref()
            .and_then(|d| d.data.get("creators"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_eq!(creators.len(), 2);
        creators.push(json!({
            "creatorType": "author",
            "firstName": "Grace",
            "lastName": "Hopper"
        }));
        h.state.update(cx, |st, cx| {
            st.patch_item_field(
                seed_keys::ITEM_LANCET,
                "creators",
                Value::Array(creators.clone()),
                cx,
            );
        });
        assert_eq!(
            h.state
                .read(cx)
                .selected_detail
                .as_ref()
                .and_then(|d| d.data.get("creators"))
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(3)
        );

        // Cycle role of added creator from "author" -> "editor"
        creators[2]["creatorType"] = json!("editor");
        h.state.update(cx, |st, cx| {
            st.patch_item_field(
                seed_keys::ITEM_LANCET,
                "creators",
                Value::Array(creators.clone()),
                cx,
            );
        });
        assert_eq!(
            h.state
                .read(cx)
                .selected_detail
                .as_ref()
                .and_then(|d| d.data.get("creators"))
                .and_then(|c| c.get(2))
                .and_then(|c| c.get("creatorType"))
                .and_then(Value::as_str),
            Some("editor")
        );

        // Remove creator
        creators.pop();
        h.state.update(cx, |st, cx| {
            st.patch_item_field(
                seed_keys::ITEM_LANCET,
                "creators",
                Value::Array(creators),
                cx,
            );
        });
        assert_eq!(
            h.state
                .read(cx)
                .selected_detail
                .as_ref()
                .and_then(|d| d.data.get("creators"))
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(2)
        );

        // 3. Related items link & unlink
        {
            let db = h.state.read(cx).db();
            let linked = add_related(
                db,
                seed_keys::ITEM_LANCET,
                &[seed_keys::ITEM_GPU.to_owned()],
            )
            .expect("add_related succeeds");
            assert!(
                linked
                    .related
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .any(|r| r.key == seed_keys::ITEM_GPU),
                "ITEM_GPU should be linked as related"
            );
            let unlinked = remove_related(
                db,
                seed_keys::ITEM_LANCET,
                &[seed_keys::ITEM_GPU.to_owned()],
            )
            .expect("remove_related succeeds");
            assert!(
                !unlinked
                    .related
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .any(|r| r.key == seed_keys::ITEM_GPU),
                "ITEM_GPU should be unlinked"
            );
        }

        // 4. Zotero v9 Rich Note HTML AST round-trip (headings, inline marks, colors, tables,
        // math, blue citations, clickable PDF annotation back-links, AND RTL Arabic/Hebrew dir="rtl")
        let seeded_note_html = get_item_detail(h.state.read(cx).db(), seed_keys::NOTE_RICH_V9)
            .expect("query note")
            .expect("note exists")
            .data
            .get("note")
            .and_then(Value::as_str)
            .expect("note html string")
            .to_owned();
        assert!(is_rich_zotero_html(&seeded_note_html));

        let (doc, meta) = parse_note(&seeded_note_html).expect("parse v9 note");
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Heading { level: 1 })
                && doc.blocks[0]
                    .attrs
                    .as_ref()
                    .and_then(|a| a.get("dir"))
                    .and_then(Value::as_str)
                    == Some("rtl"),
            "expected RTL Arabic H1 heading, got {:?}",
            doc.blocks[0]
        );
        // Verify inline bold, highlight color, and text color
        let has_styled_runs = doc.blocks.iter().any(|b| {
            matches!(b.kind, BlockKind::Text)
                && b.text.runs.iter().any(|r| r.marks.bold)
                && b.text.runs.iter().any(|r| {
                    r.marks.bg_color.as_ref().is_some_and(|c| {
                        let lower = c.0.to_ascii_lowercase();
                        lower.starts_with("#ffd400") || lower == "rgb(255, 212, 0)"
                    })
                })
                && b.text.runs.iter().any(|r| {
                    r.marks.text_color.as_ref().is_some_and(|c| {
                        let lower = c.0.to_ascii_lowercase();
                        lower == "#2b5fa8" || lower == "rgb(43, 95, 168)"
                    })
                })
        });
        assert!(
            has_styled_runs,
            "expected bold, highlight, and text color runs"
        );

        // Verify clickable PDF annotation back-link & blue citation
        let has_backlink_and_citation = doc.blocks.iter().any(|b| {
            matches!(b.kind, BlockKind::Text)
                && b.text.runs.iter().any(|r| {
                    r.marks.annotation.as_ref().is_some_and(|ann| {
                        ann.attrs
                            .pointer("/annotation/attachmentURI")
                            .and_then(Value::as_str)
                            .is_some_and(|u| u.contains(seed_keys::ATT_LANCET_PDF))
                            && ann
                                .attrs
                                .pointer("/annotation/position/pageIndex")
                                .and_then(Value::as_i64)
                                == Some(1)
                    })
                })
                && b.text.runs.iter().any(|r| {
                    matches!(
                        &r.marks.inline,
                        Some(InlineKind::Citation(a))
                            if a.pointer("/citation/citationItems/0/locator")
                                .and_then(Value::as_str)
                                == Some("2")
                    )
                })
        });
        assert!(
            has_backlink_and_citation,
            "expected PDF annotation back-link and citation"
        );

        // Verify table, inline math, and RTL Hebrew blockquote
        assert!(doc.blocks.iter().any(|b| matches!(
            &b.kind,
            BlockKind::Table(t) if t.rows.len() == 3 && t.header_rows == 1
        )));
        assert!(doc.blocks.iter().any(|b| {
            matches!(b.kind, BlockKind::Text)
                && b.text.runs.iter().any(|r| {
                    matches!(&r.marks.inline, Some(InlineKind::Math(tex)) if tex == "AUC = 0.94")
                })
        }));
        assert!(doc.blocks.iter().any(|b| {
            matches!(b.kind, BlockKind::Quote)
                && b.children
                    .iter()
                    .any(|c| c.text.plain_text().contains("ציטוט בעברית"))
        }));
        assert_eq!(block_dir(Some("rtl"), "ملخص الدراسة"), Dir::Rtl);
        assert_eq!(block_align(None, Dir::Rtl), BlockAlign::Right);

        // Full HTML serialize -> re-parse round-trip must be lossless
        let roundtripped_html = serialize_note(&doc, &meta);
        assert!(roundtripped_html.starts_with("<div data-schema-version=\"9\">"));
        assert!(roundtripped_html.contains("dir=\"rtl\""));
        let (doc2, meta2) = parse_note(&roundtripped_html).expect("reparse v9 note");
        assert_eq!(serialize_note(&doc2, &meta2), roundtripped_html);
    });
}

// =================================================================================================
// 4. PDF Reader, Search, Academic Overlays & Continuous Reading View
// =================================================================================================

fn mk_word(text: &str, x: f32, y: f32, w: f32, h: f32, line: u32) -> TextWord {
    TextWord {
        text: text.to_owned(),
        x,
        y,
        w,
        h,
        line,
        vertical: false,
        style: Default::default(),
    }
}

fn mk_line(line: u32, start_x: f32, y: f32, tokens: &[&str]) -> Vec<TextWord> {
    let mut x = start_x;
    tokens
        .iter()
        .map(|tok| {
            let w = (tok.len() as f32 * 0.011).max(0.018);
            let tw = mk_word(tok, x, y, w, 0.015, line);
            x += w + 0.009;
            tw
        })
        .collect()
}

#[test]
fn scenario_4_pdf_reader_search_academic_overlays_crops_and_reading_view() {
    // 1. Built-in demo PDF open (and checked-in repo demo PDF if available)
    let demo_doc = PdfDocumentData::load(None, "Enhanced Recovery Clinical Consensus");
    assert!(
        demo_doc.page_count() >= 2,
        "demo PDF should have multiple pages"
    );

    if let Some(repo_pdf) = find_repo_demo_pdf() {
        let real_doc = PdfDocumentData::load(repo_pdf.to_str(), "Repo Demo Article");
        assert!(
            real_doc.page_count() >= 1,
            "checked-in demo-article.pdf should open"
        );
    }

    // 2. Single-word, multi-word, and case-insensitive search (`search_document`)
    let single = demo_doc.search_document("recovery");
    let upper = demo_doc.search_document("RECOVERY");
    assert!(!single.is_empty(), "expected matches for 'recovery'");
    assert_eq!(single.len(), upper.len(), "search must be case-insensitive");

    let multi = demo_doc.search_document("Enhanced Recovery");
    assert!(!multi.is_empty(), "expected multi-word phrase matches");
    assert!(multi
        .iter()
        .all(|m| !m.rects.is_empty() && !m.snippet.is_empty()));

    // 3. Cropped figure `RenderImage` bitmap generation on demo PDF
    let crop = demo_doc.crop_region_image(
        0,
        NormalizedRect {
            x: 0.10,
            y: 0.10,
            w: 0.50,
            h: 0.30,
        },
        1.5,
    );
    assert!(
        crop.is_some(),
        "crop_region_image must return a valid RenderImage bitmap"
    );

    // 4. Area PNG filename sanitization
    let sanitized = sanitize_export_filename("Figure 1: A/B*C? <crop>.png");
    assert_eq!(sanitized, "Figure_1_A_BC_crop.png");
    assert!(!sanitized
        .chars()
        .any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '<' | '>' | ' ')));
    assert_eq!(sanitize_export_filename("   "), "area_crop");
    assert_eq!(sanitize_export_filename("../../secret.png"), "secret.png");
    let default_name = default_area_export_filename(2, "ann:1/2");
    assert!(
        default_name.starts_with("zinc_area_p3_"),
        "got {default_name}"
    );
    assert!(default_name.ends_with(".png"), "got {default_name}");

    // 5. `place_floating_card` clamping (above, flip-below, left clamp, right clamp)
    let p_above = place_floating_card(
        NormalizedRect {
            x: 0.45,
            y: 0.55,
            w: 0.10,
            h: 0.02,
        },
        800.0,
        1000.0,
        360.0,
        200.0,
    );
    assert!(p_above.placed_above);
    let p_below = place_floating_card(
        NormalizedRect {
            x: 0.45,
            y: 0.03,
            w: 0.10,
            h: 0.02,
        },
        800.0,
        1000.0,
        360.0,
        200.0,
    );
    assert!(!p_below.placed_above);
    let p_left = place_floating_card(
        NormalizedRect {
            x: 0.0,
            y: 0.50,
            w: 0.04,
            h: 0.02,
        },
        800.0,
        1000.0,
        360.0,
        200.0,
    );
    assert!((p_left.left - 8.0).abs() < 1e-3);
    let p_right = place_floating_card(
        NormalizedRect {
            x: 0.95,
            y: 0.50,
            w: 0.04,
            h: 0.02,
        },
        800.0,
        1000.0,
        360.0,
        200.0,
    );
    assert!((p_right.left - (800.0 - 360.0 - 8.0)).abs() < 1e-3);

    // 6. Academic Overlays: inline numeric & author-year citations, figure/table mentions,
    // supplementary mentions, and bibliography reverse-jump
    let mut p0 = mk_line(
        1,
        0.10,
        0.18,
        &[
            "As", "shown", "in", "Figure", "1", "and", "Table", "2,", "prior", "work", "[1,", "2]",
        ],
    );
    p0.extend(mk_line(
        2,
        0.10,
        0.24,
        &[
            "confirms",
            "(Smith,",
            "2020)",
            "with",
            "Supplementary",
            "Fig.",
            "S1",
            "and",
            "Appendix",
            "A.",
        ],
    ));
    let mut p1 = mk_line(1, 0.10, 0.15, &["References"]);
    p1.extend(mk_line(
        2,
        0.10,
        0.20,
        &[
            "[1]",
            "Smith,",
            "J.",
            "(2020).",
            "Perioperative",
            "pathways.",
        ],
    ));
    p1.extend(mk_line(
        3,
        0.10,
        0.25,
        &[
            "[2]",
            "Vance,",
            "E.",
            "(2025).",
            "Radiology",
            "calibration.",
        ],
    ));
    let synth_doc = PdfDocumentData {
        bytes: Arc::new(Vec::new()),
        is_demo: true,
        page_dims: vec![(612.0, 792.0); 2],
        page_labels: Vec::new(),
        page_texts: vec![
            p0.iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            p1.iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        ],
        page_words: vec![p0, p1],
        outline: Vec::new(),
        annotations: Vec::new(),
        later_words: Default::default(),
        rules: Default::default(),
    };
    let refs = extract_references_from_pdf(&synth_doc);
    assert!(
        refs.len() >= 2,
        "expected at least 2 extracted references, got {}",
        refs.len()
    );
    let author_year_index = vec![
        (1usize, "smith".to_owned(), Some("2020".to_owned())),
        (2usize, "vance".to_owned(), Some("2025".to_owned())),
    ];
    let intel = DocumentIntelligence::analyze(&synth_doc, &author_year_index);

    let cites = intel.citations_on_page(0);
    assert!(
        cites
            .iter()
            .any(|c| c.ref_indices.contains(&1) && c.ref_indices.contains(&2)),
        "expected numeric citation [1, 2], got {cites:?}"
    );
    assert!(
        cites.iter().any(|c| c.raw_text.contains("Smith")),
        "expected author-year citation (Smith, 2020), got {cites:?}"
    );

    let mentions = intel.mentions_on_page(0);
    assert!(mentions.iter().any(|m| m.kind == "figure" && m.number == 1));
    assert!(mentions.iter().any(|m| m.kind == "table" && m.number == 2));

    let supp = intel.supplementary_on_page(0);
    assert!(supp.iter().any(|s| s.label == "Supplementary Fig. S1"));
    assert!(supp.iter().any(|s| s.label == "Appendix A"));

    let bibs = intel.bib_entries_on_page(1);
    assert!(bibs.len() >= 2, "expected bib entries on References page");
    assert_eq!(
        intel.first_citation_for_ref(1).map(|c| c.page_index),
        Some(0),
        "reverse-jump from ref [1] should resolve back to page 0"
    );

    // 7. Continuous Reading View: cross-page sentence stitching, inline citations, inline Table 1
    let stitch_p0 = mk_line(
        1,
        0.10,
        0.82,
        &["This", "sentence", "continues", "across", "the", "page"],
    );
    let stitch_p1 = mk_line(
        1,
        0.10,
        0.12,
        &["boundary", "with", "citation", "[1]", "seamlessly."],
    );
    let stitch_doc = PdfDocumentData {
        bytes: Arc::new(Vec::new()),
        is_demo: true,
        page_dims: vec![(612.0, 792.0); 2],
        page_labels: Vec::new(),
        page_texts: vec![
            stitch_p0
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            stitch_p1
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        ],
        page_words: vec![stitch_p0, stitch_p1],
        outline: Vec::new(),
        annotations: Vec::new(),
        later_words: Default::default(),
        rules: Default::default(),
    };
    let stitched = build_structured_blocks(&stitch_doc);
    assert!(
        stitched.iter().any(|b| match b {
            ReflowBlock::Paragraph {
                text,
                inline_citations,
                ..
            } => text.contains("page boundary") && inline_citations.contains(&1),
            _ => false,
        }),
        "expected cross-page stitched paragraph with inline citation [1], got {stitched:?}"
    );
    assert_eq!(
        extract_inline_citations("Matches [1, 3] and [4–5]."),
        vec![1, 3, 4, 5]
    );

    // Verify demo PDF produces inline Figure 1 & structured 4x4 Table 1 in Reading View
    let demo_blocks = build_structured_blocks(&demo_doc);
    let demo_figs = extract_figures_from_pdf(&demo_doc);
    assert!(
        !demo_figs.is_empty(),
        "expected extracted figures from demo PDF"
    );
    assert!(
        demo_blocks.iter().any(|b| matches!(
            b,
            ReflowBlock::Table { label: Some(l), headers, rows, .. }
                if l == "Table 1" && headers.len() == 4 && rows.len() == 4
        )),
        "expected structured 4x4 Table 1 in continuous Reading View"
    );
}

// =================================================================================================
// 5. WebViews, Citations, Translators & RTL/Bidi
// =================================================================================================

#[test]
fn scenario_5_webviews_citations_translators_plugins_and_bidi() {
    // 5a. WebViews: HTML snapshots & EPUB classification + URL percent-encoding
    assert!(is_web_tab_content_type("text/html; charset=utf-8", None));
    assert!(is_web_tab_content_type("application/epub+zip", None));
    assert!(is_web_tab_content_type("", Some("/papers/snapshot.html")));
    assert!(is_web_tab_content_type(
        "",
        Some("C:\\Books\\monograph.epub")
    ));
    assert!(!is_web_tab_content_type(
        "application/pdf",
        Some("paper.pdf")
    ));
    assert_eq!(
        percent_encode_query_value("a+b & c/d"),
        "a%2Bb%20%26%20c%2Fd"
    );

    let snap_url = build_web_tab_url(
        &WebTabKind::Snapshot {
            title: "Saved Page".into(),
            file_path: Some("/tmp/my+paper & notes.html".into()),
            url: None,
        },
        23119,
    )
    .expect("snapshot URL built");
    assert!(snap_url.contains("127.0.0.1:23119/reader/snapshot?path="));
    assert!(snap_url.contains("my%2Bpaper%20%26%20notes.html"));

    let epub_url = build_web_tab_url(
        &WebTabKind::Epub {
            title: "Book".into(),
            file_path: "/books/Volume 1.epub".into(),
        },
        23119,
    )
    .expect("epub URL built");
    assert!(epub_url.contains("/reader/epub?path=%2Fbooks%2FVolume%201.epub"));

    // 5b. Citations: citeproc-js (default) + Hayagriva + 36-style catalogue + Zotero Style Repo index
    let runtime = CiteRuntime::new();
    let sample_article = json!({
        "key": "CITE0001",
        "itemType": "journalArticle",
        "title": "Enhanced recovery after surgery in liver transplantation",
        "creators": [
            { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
            { "creatorType": "author", "firstName": "Alan", "lastName": "Jones" }
        ],
        "publicationTitle": "New England Journal of Medicine",
        "volume": "382",
        "pages": "123-130",
        "date": "2020-03-15",
        "DOI": "10.1000/xyz123"
    });

    for engine in [CiteRuntimeEngine::CiteprocJs, CiteRuntimeEngine::Hayagriva] {
        let out = runtime
            .format_items(
                engine,
                "apa",
                &[sample_article.clone()],
                CiteOutputFormat::Text,
            )
            .expect("APA formatting should succeed");
        assert!(out.citation.contains("Smith") && out.citation.contains("2020"));
        assert!(out.bibliography.contains("Enhanced recovery after surgery"));
    }

    let all_styles = search_styles("", None);
    assert!(
        all_styles.len() >= 36,
        "expected >= 36 built-in CSL styles, got {}",
        all_styles.len()
    );

    let repo_json = r#"[
        {"name":"apa","title":"American Psychological Association 7th edition","format":"author-date","fields":["psychology"],"updated":"2025-01-10"},
        {"name":"nature","title":"Nature","format":"numeric","fields":["science"],"updated":"2025-02-01"},
        {"name":"oscola","title":"OSCOLA","format":"note","fields":["law"],"updated":"2024-11-12"}
    ]"#;
    let installed: HashSet<String> = ["apa".to_owned()].into_iter().collect();
    let repo_entries = parse_zotero_styles_index(repo_json, &installed).expect("parse repo index");
    assert_eq!(repo_entries.len(), 3);
    assert!(
        repo_entries
            .iter()
            .find(|e| e.id == "apa")
            .unwrap()
            .installed
    );
    let numeric_hits = search_repo_styles(&repo_entries, "nat", Some("numeric"), 10);
    assert_eq!(numeric_hits.len(), 1);
    assert_eq!(numeric_hits[0].id, "nature");

    // 5c. Translators + SSRF Guard + Declarative WASM Plugin UI Tree Dispatch
    assert!(is_safe_public_url("https://arxiv.org/abs/2401.00001"));
    assert!(!is_safe_public_url("http://127.0.0.1:23119/connector"));
    assert!(!is_safe_public_url(
        "http://169.254.169.254/latest/meta-data/"
    ));
    assert!(!is_safe_public_url("file:///etc/passwd"));
    assert!(!is_safe_public_url("http://[::1]:8080/"));

    let synthetic_translator = r#"{
        "translatorID": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        "label": "Test Web Translator",
        "target": "^https?://example\\.org/paper/",
        "priority": 100,
        "translatorType": 4
    }
    function detectWeb(doc, url) {
        return doc.querySelector("meta[name='citation_title']") ? "journalArticle" : false;
    }
    function doWeb(doc, url) {
        var item = new Zotero.Item("journalArticle");
        item.title = ZU.trimInternal(ZU.xpathText(doc, '//meta[@name="citation_title"]/@content'));
        item.date = ZU.strToISO(ZU.xpathText(doc, '//meta[@name="citation_date"]/@content'));
        item.url = url;
        item.complete();
    }"#;
    let html = r#"<!doctype html><html><head>
        <meta name="citation_title" content="  Native QuickJS Translators  ">
        <meta name="citation_date" content="April 5, 2026">
    </head><body></body></html>"#;
    let tr_res = run_web_translator_source(
        synthetic_translator,
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        "Test Web Translator",
        "https://example.org/paper/42",
        html,
        false,
    )
    .expect("QuickJS web translator executes offline");
    assert_eq!(tr_res.detected_type.as_deref(), Some("journalArticle"));
    assert_eq!(tr_res.items[0]["title"], "Native QuickJS Translators");
    assert_eq!(tr_res.items[0]["date"], "2026-04-05");

    // Catalog discovery smoke check (uses checked-in Zotero translators when present)
    let _catalog = TranslatorCatalog::discover();

    // Declarative WASM plugin UI tree dispatch
    let mut ui_tree = PluginUiTree {
        plugin_id: "sample@zinc.example".into(),
        surface: "item-pane".into(),
        title: "Sample Plugin".into(),
        root: PluginUiNode::Stack {
            horizontal: false,
            gap: 8.0,
            children: vec![
                PluginUiNode::Toggle {
                    id: "auto-sync".into(),
                    label: "Auto Sync".into(),
                    checked: false,
                },
                PluginUiNode::Input {
                    id: "api-tag".into(),
                    placeholder: "Tag".into(),
                    value: String::new(),
                },
                PluginUiNode::Button {
                    id: "run-now".into(),
                    label: "Run".into(),
                    primary: true,
                    disabled: false,
                },
            ],
        },
    };
    assert!(ui_tree.root.apply_control_update("auto-sync", &json!(true)));
    assert!(ui_tree
        .root
        .apply_control_update("api-tag", &json!("clinical")));
    assert!(ui_tree.root.apply_control_update("run-now", &json!({})));
    assert!(!ui_tree
        .root
        .apply_control_update("nonexistent", &json!(true)));
    if let PluginUiNode::Stack { children, .. } = &ui_tree.root {
        assert!(matches!(
            children[0],
            PluginUiNode::Toggle { checked: true, .. }
        ));
        assert!(matches!(&children[1], PluginUiNode::Input { value, .. } if value == "clinical"));
    }

    // 5d. RTL/Bidi: Arabic, Hebrew, Persian, mixed RTL/LTR, field_direction, UTF-8/emoji/CJK truncation
    assert_eq!(base_dir("العربية في الطب", Dir::Ltr), Dir::Rtl);
    assert_eq!(base_dir("123 שלום עולם", Dir::Ltr), Dir::Rtl);
    assert!(is_rtl("پژوهش پزشکی"));
    assert_eq!(base_dir("Hello العربية", Dir::Ltr), Dir::Ltr);
    assert_eq!(field_direction("DOI", None, Some("ar")), FieldDir::Ltr);
    assert_eq!(
        field_direction("citationKey", None, Some("he")),
        FieldDir::Ltr
    );
    assert_eq!(field_direction("title", None, Some("ar")), FieldDir::Rtl);
    assert_eq!(field_direction("title", None, Some("fa-IR")), FieldDir::Rtl);
    assert_eq!(field_direction("title", None, None), FieldDir::Auto);
    let isolated = bidi_isolate("مرحبا 2026", Dir::Rtl);
    assert!(isolated.starts_with('\u{2067}') && isolated.ends_with('\u{2069}'));
    assert_eq!(safe_truncate_chars("👩‍🔬🧬研究مرحبا", 4), "👩‍🔬🧬…");
}

// =================================================================================================
// 6. Large-Library Stress Test (2,000 items)
// =================================================================================================

#[test]
fn scenario_6_large_library_stress_test_2000_items() {
    let seed_start = Instant::now();
    let fixture = seed_large_library(2_000).expect("seed 2,000 synthetic items");
    let seed_ms = seed_start.elapsed().as_millis();
    assert!(
        seed_ms < 15_000,
        "seeding 2,000 items took too long: {seed_ms} ms"
    );

    let db = fixture.open_db().expect("open large library db");

    // 1. Full list query (2,000 items across paginated 1,000-item slices)
    let t_list = Instant::now();
    let page1 = list_items(
        &db,
        &ListOptions {
            library: Some(1),
            limit: Some(1_000),
            offset: Some(0),
            sort: Some("year".into()),
            dir: Some("desc".into()),
            ..Default::default()
        },
    )
    .expect("list_items page 1");
    let page2 = list_items(
        &db,
        &ListOptions {
            library: Some(1),
            limit: Some(1_000),
            offset: Some(1_000),
            sort: Some("year".into()),
            dir: Some("desc".into()),
            ..Default::default()
        },
    )
    .expect("list_items page 2");
    let list_ms = t_list.elapsed().as_millis();
    assert_eq!(page1.total, 2_000);
    assert_eq!(page1.items.len() + page2.items.len(), 2_000);
    assert!(
        list_ms < 3_000,
        "full list of 2,000 items exceeded budget: {list_ms} ms"
    );

    // 2. Year grouping
    let t_group = Instant::now();
    let grouped = list_item_groups(
        &db,
        "year",
        Some("desc"),
        &ListOptions {
            library: Some(1),
            ..Default::default()
        },
    )
    .expect("list_item_groups year");
    let group_ms = t_group.elapsed().as_millis();
    assert_eq!(
        grouped.groups.len(),
        21,
        "expected 21 year buckets (2006..=2026)"
    );
    let summed: i64 = grouped.groups.iter().map(|g| g.count).sum();
    assert_eq!(summed, 2_000);
    assert!(
        group_ms < 2_000,
        "year grouping exceeded budget: {group_ms} ms"
    );

    // 3. Title quick search
    let t_search = Instant::now();
    let found = list_items(
        &db,
        &ListOptions {
            library: Some(1),
            q: Some("retained-mode GPU layout".into()),
            qmode: Some("titleCreatorYear".into()),
            limit: Some(500),
            ..Default::default()
        },
    )
    .expect("title quick search");
    let search_ms = t_search.elapsed().as_millis();
    assert!(
        found.total >= 200,
        "expected >= 200 matching GPU layout items, got {}",
        found.total
    );
    assert!(
        search_ms < 2_000,
        "title search exceeded budget: {search_ms} ms"
    );

    // 4. Duplicate detection
    let t_dups = Instant::now();
    let dups = detect_duplicate_sets(&db, Some(1)).expect("detect_duplicate_sets");
    let dup_ms = t_dups.elapsed().as_millis();
    assert!(
        dups.len() >= 10,
        "expected >= 10 duplicate sets from seeded DOI/title pairs, got {}",
        dups.len()
    );
    assert!(
        dup_ms < 5_000,
        "duplicate detection exceeded budget: {dup_ms} ms"
    );
}
