//! Formal verification (Kani) and regression tests for the pure parts of Zotero sync:
//! batch chunking, `limit`/`start` pagination, pause/backoff arithmetic, conflict policy and
//! calendar arithmetic used to compare server timestamps.
//!
//! Run the proofs that must pass:
//!   `cargo kani -p zn-sync --harness kani_proofs::proofs`
//! Run the reproductions of known bugs (each is EXPECTED to fail verification):
//!   `cargo kani -p zn-sync --harness kani_proofs::known_bugs`
//! Run the ignored regression tests (each is EXPECTED to fail until the bug is fixed):
//!   `cargo test -p zn-sync --lib kani_proofs -- --ignored`

#[cfg(kani)]
mod proofs {
    use crate::websync::client::{days_from_civil, pause_deadline, retry_after_from_value};
    use crate::websync::pull::{self, pending_delete_wins, remote_edit_wins, remote_unchanged_since_base};
    use crate::websync::push;
    use crate::websync::service::{GROUP_PAGE_SIZE, next_page_start};

    // Zotero accepts at most 50 objects per write request and 50 keys per `itemKey` read.
    const ZOTERO_MAX_OBJECTS_PER_REQUEST: usize = 50;
    const _: () = assert!(pull::BATCH > 0 && pull::BATCH <= ZOTERO_MAX_OBJECTS_PER_REQUEST);
    const _: () = assert!(push::BATCH > 0 && push::BATCH <= ZOTERO_MAX_OBJECTS_PER_REQUEST);
    const _: () = assert!(GROUP_PAGE_SIZE > 0 && GROUP_PAGE_SIZE <= 100);

    /// Same chunking call the pull and push loops use: `slice.chunks(BATCH)`.
    fn check_chunking(batch: usize) {
        // Two full batches plus a partial one. Item contents are irrelevant to chunking, so the data is
        // concrete and only the length is symbolic (a symbolic array made the solver run out of memory).
        const MAX: usize = 101;
        let items = [0u8; MAX];
        let n: usize = kani::any();
        kani::assume(n <= MAX);
        let all = &items[..n];

        let mut seen = 0usize;
        let mut chunks = 0usize;
        for chunk in all.chunks(batch) {
            assert!(!chunk.is_empty());
            assert!(chunk.len() <= ZOTERO_MAX_OBJECTS_PER_REQUEST);
            // Contiguous and in order: each chunk starts exactly where the previous one ended.
            assert!(chunk.as_ptr() as usize - all.as_ptr() as usize == seen);
            seen += chunk.len();
            chunks += 1;
        }
        assert!(seen == n);
        assert!(chunks == n.div_ceil(batch));
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn pull_chunking_covers_every_item_once() {
        check_chunking(pull::BATCH);
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn push_chunking_covers_every_item_once() {
        check_chunking(push::BATCH);
    }

    /// Honest server: pages of `limit`, last page short. The loop terminates after exactly
    /// `total / limit + 1` requests and sees every item once.
    #[kani::proof]
    #[kani::unwind(8)]
    fn group_pagination_visits_exactly_total() {
        let total: usize = kani::any();
        kani::assume(total <= 450);
        let limit = GROUP_PAGE_SIZE;

        let mut start = 0usize;
        let mut visited = 0usize;
        let mut requests = 0usize;
        loop {
            let page_len = core::cmp::min(limit, total.saturating_sub(start));
            visited += page_len;
            requests += 1;
            match next_page_start(start, page_len, limit) {
                Some(next) => {
                    assert!(next == start + limit);
                    start = next;
                }
                None => break,
            }
            assert!(requests <= total / limit + 1);
        }
        assert!(visited == total);
        assert!(requests == total / limit + 1);
    }

    /// The pause deadline never moves backwards, never drops below `now + ms` while that
    /// does not overflow, and saturates instead of wrapping.
    #[kani::proof]
    fn pause_deadline_is_monotonic_and_saturates() {
        let current: i64 = kani::any();
        let now: i64 = kani::any();
        let ms: i64 = kani::any();
        let next = pause_deadline(current, now, ms);
        assert!(next >= current);
        assert!(next >= now.saturating_add(ms));
        assert!(next == current || next == now.saturating_add(ms));
    }

    /// A delta-seconds `Retry-After` (up to 4 digits here) converts exactly to milliseconds,
    /// never negative, so `pause()` always sees a usable delay.
    #[kani::proof]
    #[kani::unwind(6)]
    fn retry_after_delta_seconds_is_exact_and_non_negative() {
        let digits: [u8; 4] = kani::any();
        let mut i = 0;
        while i < 4 {
            kani::assume(digits[i].is_ascii_digit());
            i += 1;
        }
        let now: i64 = kani::any();
        let s = core::str::from_utf8(&digits).unwrap();
        let secs = (digits[0] - b'0') as i64 * 1000
            + (digits[1] - b'0') as i64 * 100
            + (digits[2] - b'0') as i64 * 10
            + (digits[3] - b'0') as i64;
        assert!(retry_after_from_value(s, now) == Some(secs * 1000));
    }

    /// With a real clock (never negative) `gate()`'s `until - now` cannot overflow and the
    /// `wait as u64` cast is exact.
    #[kani::proof]
    fn gate_wait_cannot_overflow_with_real_clock() {
        let current: i64 = kani::any();
        let now: i64 = kani::any();
        let ms: i64 = kani::any();
        let later: i64 = kani::any();
        kani::assume(current >= 0 && now >= 0 && later >= now);
        kani::assume(ms > 0);
        let until = pause_deadline(current, now, ms);
        let wait = until.checked_sub(later);
        assert!(wait.is_some());
        let wait = wait.unwrap();
        if wait > 0 {
            assert!((wait as u64) as i64 == wait);
        }
    }

    /// A remote edit never overwrites a pending local edit that is at least as new, and a
    /// remote that is unchanged since the baseline never overwrites anything.
    #[kani::proof]
    fn conflict_policy_never_discards_newer_or_equal_local_edit() {
        let base: i64 = kani::any();
        let remote_ms: i64 = kani::any();
        let local_ms: i64 = kani::any();

        if remote_unchanged_since_base(base, remote_ms) {
            assert!(base > 0 && remote_ms <= base);
        }
        if remote_edit_wins(remote_ms, local_ms) {
            assert!(remote_ms > local_ms);
        }
        if local_ms >= remote_ms {
            assert!(!remote_edit_wins(remote_ms, local_ms));
        }
        // Exactly one side wins: deterministic and total.
        assert!(remote_edit_wins(remote_ms, local_ms) != (local_ms >= remote_ms));
        // A strictly newer pending delete is kept.
        let outbox_ms: i64 = kani::any();
        if outbox_ms > remote_ms {
            assert!(pending_delete_wins(outbox_ms, remote_ms));
        }
    }

    /// Independent oracle for the proleptic Gregorian day count (days since 1970-01-01),
    /// valid for years >= 1.
    fn oracle_days(y: i64, m: u32, d: u32) -> i64 {
        const CUM: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let yy = y - 1;
        let before_year = 365 * yy + yy / 4 - yy / 100 + yy / 400;
        let mut doy = CUM[(m - 1) as usize] + (d as i64 - 1);
        if leap && m > 2 {
            doy += 1;
        }
        before_year + doy - 719_162
    }

    /// Every date the 4-digit-year ISO parser can produce agrees with the oracle (so
    /// `dateModified` comparisons are correct) and no arithmetic overflows.
    #[kani::proof]
    #[kani::unwind(1)]
    fn days_from_civil_matches_oracle_for_four_digit_years() {
        let y: i64 = kani::any();
        let m: u32 = kani::any();
        let d: u32 = kani::any();
        kani::assume((1..=9999).contains(&y));
        kani::assume((1..=12).contains(&m));
        kani::assume((1..=31).contains(&d));
        assert!(days_from_civil(y, m, d) == oracle_days(y, m, d));
    }

    #[kani::proof]
    #[kani::unwind(1)]
    fn days_from_civil_epoch_and_negative_years_do_not_overflow() {
        assert!(days_from_civil(1970, 1, 1) == 0);
        let y: i64 = kani::any();
        let m: u32 = kani::any();
        let d: u32 = kani::any();
        kani::assume((-9999..=9999).contains(&y));
        kani::assume((1..=12).contains(&m));
        kani::assume((1..=31).contains(&d));
        let days = days_from_civil(y, m, d);
        // ms arithmetic used by parse_iso_ms: days * 86_400 * 1000 stays in i64.
        assert!(days.checked_mul(86_400_000).is_some());
    }
}

/// Harnesses that reproduce real defects. Each is EXPECTED to FAIL verification.
#[cfg(kani)]
mod known_bugs {
    use crate::websync::client::days_from_civil;
    use crate::websync::pull::{pending_delete_wins, remote_edit_wins};

    /// BUG 1: `days_from_civil` overflows for large years. `parse_http_or_iso_date_ms`
    /// feeds it an unbounded `i64` year taken from a server `Retry-After` header
    /// (`Sun, 06 Nov 999999999 08:49:37 GMT`); `(days * 86_400 + ..) * 1000` then overflows
    /// (panic in debug and test builds, silent wrap in release).
    #[kani::proof]
    #[kani::unwind(1)]
    fn bug_http_date_year_overflows_i64_milliseconds() {
        let year: i64 = kani::any();
        kani::assume(year >= 0); // header year is parsed as i64
        let days = days_from_civil(year, 11, 6);
        let secs = days * 86_400 + 8 * 3600 + 49 * 60 + 37;
        let _ms = secs * 1000;
    }

    /// BUG 2 (policy inconsistency): when local and remote timestamps tie, a pending local
    /// EDIT wins but a pending local DELETE loses. Equal inputs should resolve the same way.
    #[kani::proof]
    fn bug_tie_break_differs_between_edit_and_delete() {
        let t: i64 = kani::any();
        let edit_kept = !remote_edit_wins(t, t);
        let delete_kept = pending_delete_wins(t, t);
        assert!(edit_kept == delete_kept);
    }
}

#[cfg(test)]
mod regressions {
    use std::collections::BTreeMap;
    use std::panic::catch_unwind;
    use std::sync::{Arc, Mutex};

    use zn_base::error::CoreResult;
    use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;

    use crate::websync::client::{
        ClientOptions, ZoteroWebClient, parse_http_or_iso_date_ms, parse_iso_ms, retry_after_ms,
    };
    use crate::websync::library::web_versions;
    use crate::websync::pull::{PullContext, pull_once};

    fn response_with(header: &str, value: &str) -> HttpResponse {
        let mut headers = BTreeMap::new();
        headers.insert(header.to_owned(), value.to_owned());
        HttpResponse { status: 429, headers, body: Vec::new() }
    }

    /// BUG 1 reproduction (see `known_bugs::bug_http_date_year_overflows_i64_milliseconds`).
    #[test]
    #[ignore = "BUG: a 9-digit year in an HTTP-date overflows i64 ms (panics in debug builds)"]
    fn http_date_with_huge_year_does_not_panic() {
        let r = catch_unwind(|| parse_http_or_iso_date_ms("Sun, 06 Nov 999999999 08:49:37 GMT"));
        assert!(r.is_ok(), "parse panicked on an out-of-range year");
    }

    /// BUG 3: a huge numeric offset overflows `oh * 3600` in `parse_iso_ms`.
    #[test]
    #[ignore = "BUG: timezone offset hours are unbounded, oh * 3600 overflows i64"]
    fn iso_offset_hours_overflow_does_not_panic() {
        let r = catch_unwind(|| parse_iso_ms("2020-01-01T00:00:00+9999999999999999:00"));
        assert!(r.is_ok(), "parse_iso_ms panicked on an out-of-range offset");
    }

    /// BUG 4: `t[0..2]` slices a non-ASCII 4-byte offset string off a char boundary and
    /// panics in release builds too. Remote `dateModified` flows into `parse_iso_ms` via `ms()`.
    #[test]
    #[ignore = "BUG: non-ASCII timezone suffix panics (byte index 2 is not a char boundary)"]
    fn iso_offset_with_multibyte_char_does_not_panic() {
        let r = catch_unwind(|| parse_iso_ms("2020-01-01T00:00:00+a\u{20ac}"));
        assert!(r.is_ok(), "parse_iso_ms panicked on a non-ASCII timezone");
    }

    /// BUG 5: server-controlled delay has no upper bound; `Retry-After: 99999999999`
    /// (~3170 years) pauses every request for that long.
    #[test]
    #[ignore = "BUG: Retry-After / Backoff are not capped"]
    fn retry_after_is_capped() {
        let ms = retry_after_ms(&response_with("Retry-After", "99999999999"), 1_800_000_000_000);
        assert!(ms <= 24 * 3600 * 1000, "retry delay is {ms} ms");
    }

    struct VersionHttp {
        version_header: Arc<Mutex<Option<&'static str>>>,
    }

    impl HttpBackend for VersionHttp {
        fn send(&self, _req: HttpRequest) -> CoreResult<HttpResponse> {
            let mut headers = BTreeMap::new();
            if let Some(v) = *self.version_header.lock().unwrap() {
                headers.insert("Last-Modified-Version".to_owned(), v.to_owned());
            }
            Ok(HttpResponse { status: 200, headers, body: b"{}".to_vec() })
        }
    }

    /// BUG 6: the next `since` is taken from `Last-Modified-Version` with `unwrap_or(0)` and
    /// stored unconditionally, so one response without the header resets both the pull
    /// watermark and the `If-Unmodified-Since-Version` write version to 0.
    #[test]
    #[ignore = "BUG: library version watermark can regress to 0 (missing header)"]
    fn pull_watermark_never_decreases() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let client = ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
            Ok(Some("k".into()))
        })));
        let header = Arc::new(Mutex::new(Some("7")));
        let http = VersionHttp { version_header: Arc::clone(&header) };
        let ctx = PullContext {
            db: &db,
            fs: &NativeFs,
            http: &http,
            client: &client,
            user_id: 42,
            ref_lib: None,
            data_dir: "/tmp",
            files_config: None,
            zotero_base: None,
            now_iso: Some("2026-06-01T00:00:00Z"),
        };
        pull_once(&ctx).unwrap();
        let before = web_versions(&db, 1).unwrap();
        assert_eq!((before.pull, before.write), (7, 7));

        *header.lock().unwrap() = None;
        let _ = pull_once(&ctx);
        let after = web_versions(&db, 1).unwrap();
        assert!(after.pull >= before.pull, "pull watermark went {} -> {}", before.pull, after.pull);
        assert!(after.write >= before.write, "write version went {} -> {}", before.write, after.write);
    }
}
