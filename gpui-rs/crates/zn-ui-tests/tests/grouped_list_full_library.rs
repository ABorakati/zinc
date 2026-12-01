//! Regression tests: the item list (grouped or not) must cover the WHOLE library, not just the
//! first loaded page, and group header rows must have symmetric vertical padding.
//!
//! All libraries are throwaway temp directories; `data/library.sqlite` is never touched.

use std::time::{Duration, Instant};

use gpui::App;
use zn_ui_state::GroupBy;
use zn_ui_tests::{ZnTestHarness, run_headless_gpui_with_fixture, seed_large_library};

/// Items seeded: well over one page (the app loads 500 first, the database caps one request at 1,000).
const ITEMS: usize = 1500;
/// `seed_large_library` spreads items over 21 years starting at 2006 (`2006 + i % 21`).
const FIRST_YEAR: i64 = 2006;
const YEARS: usize = 21;

fn expected_year_count(year_offset: usize) -> i64 {
    // Number of i in 0..ITEMS with i % YEARS == year_offset.
    ((ITEMS - year_offset + YEARS - 1) / YEARS) as i64
}

/// Pump background loading until every item of the current view is in memory.
fn wait_for_full_load(h: &ZnTestHarness, cx: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        h.state.update(cx, |st, cx| st.poll_service_events(cx));
        let (loaded, total) = {
            let st = h.state.read(cx);
            (st.items.len() as i64, st.total_items)
        };
        if total > 0 && loaded == total {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "list never finished loading: {loaded} of {total} items in memory"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread")]
#[test]
fn group_by_year_covers_every_year_with_full_counts() {
    let fixture = seed_large_library(ITEMS).expect("seed temp library");
    run_headless_gpui_with_fixture(fixture, |fx, cx| {
        let h = ZnTestHarness::from_fixture(fx, cx).expect("mount harness");
        wait_for_full_load(&h, cx);
        assert_eq!(h.state.read(cx).total_items, ITEMS as i64);

        h.state.update(cx, |st, cx| st.set_group_by(GroupBy::Year, cx));
        wait_for_full_load(&h, cx);

        let st = h.state.read(cx);
        assert_eq!(st.items.len(), ITEMS, "every item is loaded, not just the first page");
        let groups = zn_ui_list::displayed_groups(st);
        assert_eq!(groups.len(), YEARS, "one group per year, none missing: {groups:?}");

        let sum: i64 = groups.iter().map(|(_, n)| *n).sum();
        assert_eq!(sum, ITEMS as i64, "group counts add up to the whole library");

        for off in 0..YEARS {
            let label = (FIRST_YEAR + off as i64).to_string();
            let found = groups
                .iter()
                .find(|(l, _)| *l == label)
                .unwrap_or_else(|| panic!("year {label} is missing from {groups:?}"));
            assert_eq!(found.1, expected_year_count(off), "count for {label}");
        }
    });
}

#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread")]
#[test]
fn grouped_list_rows_reach_the_last_item_of_the_last_group() {
    let fixture = seed_large_library(ITEMS).expect("seed temp library");
    run_headless_gpui_with_fixture(fixture, |fx, cx| {
        let h = ZnTestHarness::from_fixture(fx, cx).expect("mount harness");
        h.state.update(cx, |st, cx| st.set_group_by(GroupBy::Year, cx));
        wait_for_full_load(&h, cx);

        // One continuous scroller: a header row per group plus a row per item.
        let (headers, items) = zn_ui_list::displayed_row_counts(h.state.read(cx));
        assert_eq!(headers, YEARS);
        assert_eq!(items, ITEMS, "scrollable content reaches the last item of the last group");

        // Collapsing one group removes exactly that group's rows and keeps the rest reachable.
        let (key, count) = {
            let st = h.state.read(cx);
            let g = st.groups.first().expect("at least one group");
            (g.value.clone().unwrap_or_else(|| "__none__".into()), g.count)
        };
        h.state.update(cx, |st, cx| {
            st.collapsed_groups.insert(key.clone());
            cx.notify();
        });
        let (headers, items) = zn_ui_list::displayed_row_counts(h.state.read(cx));
        assert_eq!(headers, YEARS, "collapsed groups keep their header");
        assert_eq!(items as i64, ITEMS as i64 - count, "only the collapsed group's rows disappear");
    });
}

#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread")]
#[test]
fn ungrouped_list_exposes_every_item() {
    let fixture = seed_large_library(ITEMS).expect("seed temp library");
    run_headless_gpui_with_fixture(fixture, |fx, cx| {
        let h = ZnTestHarness::from_fixture(fx, cx).expect("mount harness");
        h.state.update(cx, |st, cx| st.set_group_by(GroupBy::None, cx));
        wait_for_full_load(&h, cx);

        let st = h.state.read(cx);
        assert_eq!(st.items.len(), ITEMS);
        assert_eq!(st.total_items, ITEMS as i64);
        assert_eq!(zn_ui_list::displayed_row_counts(st), (0, ITEMS));
    });
}

#[test]
fn group_header_padding_is_symmetric() {
    for scale in [0.8_f32, 1.0, 1.25, 1.5, 2.0] {
        let (top, bottom) = zn_ui_list::group_header_padding(scale);
        assert!(top > 0.0, "header keeps some padding at scale {scale}");
        assert_eq!(top, bottom, "top and bottom padding match at scale {scale}");
    }
}
