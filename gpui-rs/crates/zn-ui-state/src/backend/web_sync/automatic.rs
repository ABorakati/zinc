//! "Sync automatically": when Zinc starts, when the person comes back to it, shortly after a change
//! made here, when zotero.org reports a change, and every few minutes.
//!
//! The main window calls [`AppState::poll_automatic_sync`] from the poll it runs anyway, so waiting
//! for the next sync never wakes the processor by itself. Automatic syncs report no toasts: a
//! failure shows in the status bar, and the next try comes later after each failure in a row.

use std::time::{Duration, Instant, SystemTime};

use gpui::Context;
use zn_services::{FullSyncSummary, load_sync_conflicts_since};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::libraries::{USER_LIBRARY, library_by_group_id};
use zn_http_fetch::live_updates::{LiveNews, LiveUpdates, ZOTERO_STREAM};
use zn_sync::websync::library::web_versions;
use zn_sync::websync::state::{SyncModeName, get_state, set_state, sync_mode};

use super::super::AppState;
use super::native::describe_summary;
use super::{WebSyncError, WebSyncErrorKind, precheck};
use crate::types::{SyncPartner, SyncState, ToastKind};

/// Lets the window and the list appear first.
const START_DELAY: Duration = Duration::from_secs(5);
/// How often the library is checked for local changes.
const CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// How long nothing may change before the changes are sent, so typing does not start a sync.
const CHANGE_DELAY: Duration = Duration::from_secs(10);
const PERIOD: Duration = Duration::from_secs(5 * 60);
/// Coming back to Zinc sooner than this after a sync starts no new one.
const RETURN_INTERVAL: Duration = Duration::from_secs(60);
/// The wait after the first failed sync; it doubles with each further one, up to the longest.
const FIRST_RETRY: Duration = Duration::from_secs(60);
const LONGEST_RETRY: Duration = Duration::from_secs(30 * 60);
/// A longer wait than this in an answer from zotero.org is taken for a mistake.
const LONGEST_SERVER_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

/// In `sync_state`: the number of the newest conflict before the sync that ran while Zinc quit. Nobody saw the later ones.
const CONFLICTS_SEEN: &str = "web_conflicts_seen_before_quit";

/// How a sync ended, as far as the next automatic one is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ending {
    Synced,
    Stopped,
    Failed,
}

impl From<WebSyncErrorKind> for Ending {
    fn from(kind: WebSyncErrorKind) -> Self {
        match kind {
            WebSyncErrorKind::Cancelled => Self::Stopped,
            _ => Self::Failed,
        }
    }
}

/// When the next automatic sync is due.
#[derive(Debug, Default)]
pub(super) struct Schedule {
    checked_at: Option<Instant>,
    /// The next sync that does not depend on a change. `None` until the first check.
    next_at: Option<Instant>,
    /// When the last sync ended, if it succeeded. Unlike `Instant`, this clock goes on while a Mac
    /// sleeps.
    synced_at: Option<SystemTime>,
    /// When the latest local change has been left alone for long enough.
    change_at: Option<Instant>,
    /// The newest entry in the queue of unsent changes at the last check.
    last_change: i64,
    /// Failed syncs in a row.
    failures: u32,
    /// zotero.org asked for no requests before this time.
    server_wait_until: Option<Instant>,
    /// The library's clock when the running sync started.
    sync_started: Option<String>,
    /// Syncs in a row during which something changed.
    changed_meanwhile: u32,
}

impl Schedule {
    /// Whether it is time to look at the library again.
    fn check_due(&mut self, now: Instant) -> bool {
        self.next_at.get_or_insert(now + START_DELAY);
        let due = self
            .checked_at
            .is_none_or(|at| now.saturating_duration_since(at) >= CHECK_INTERVAL);
        if due {
            self.checked_at = Some(now);
        }
        due
    }

    fn note_changes(&mut self, newest: i64, now: Instant) {
        // Sent changes leave the queue, and numbering starts again when it is empty.
        if newest > self.last_change {
            self.change_at = Some(now + CHANGE_DELAY);
        }
        self.last_change = newest;
    }

    fn sync_due(&self, now: Instant) -> bool {
        let reached = |at: Option<Instant>| at.is_some_and(|at| at <= now);
        if self.server_wait_until.is_some_and(|until| until > now) {
            return false;
        }
        // While syncs fail, a change waits for the next try.
        reached(self.next_at) || (self.failures == 0 && reached(self.change_at))
    }

    /// The person came back to Zinc, maybe after working on another computer. The sync at the start,
    /// and the wait after a sync that failed or was stopped, stay as they are.
    fn returned(&mut self, now: Instant, clock: SystemTime) {
        let Some(synced_at) = self.synced_at else {
            return;
        };
        if clock.duration_since(synced_at).is_ok_and(|since| since < RETURN_INTERVAL) {
            return;
        }
        if let Some(next_at) = &mut self.next_at {
            *next_at = now.min(*next_at);
            self.checked_at = None;
        }
    }

    /// zotero.org reported a change that this library does not have. After a sync that failed or was
    /// stopped, the next one brings it.
    fn reported(&mut self, now: Instant) {
        if self.synced_at.is_some() {
            self.next_at = Some(now);
        }
    }

    /// zotero.org reports changes from now on. A sync brings the ones from before, at least
    /// [`RETURN_INTERVAL`] after the last one.
    fn listening(&mut self, now: Instant, clock: SystemTime) {
        if let (Some(synced_at), Some(next_at)) = (self.synced_at, &mut self.next_at) {
            let since = clock.duration_since(synced_at).unwrap_or_default();
            *next_at = (now + RETURN_INTERVAL.saturating_sub(since)).min(*next_at);
        }
    }

    /// The person pressed Sync Now, connected an account or turned automatic sync on.
    pub(super) fn reset(&mut self) {
        self.failures = 0;
        self.next_at = None;
    }

    pub(super) fn wait_for_server(&mut self, wait: Duration, now: Instant) {
        let until = now + wait.min(LONGEST_SERVER_WAIT);
        self.server_wait_until = self.server_wait_until.max(Some(until));
    }

    fn started(&mut self, clock: Option<String>) {
        self.change_at = None;
        self.sync_started = clock;
    }

    /// `newest` is the newest unsent change, and `changed` says whether one was made during the sync.
    fn finished(&mut self, ending: Ending, newest: i64, changed: bool, now: Instant) {
        self.last_change = newest;
        self.change_at = None;
        if !changed {
            self.changed_meanwhile = 0;
        } else if ending != Ending::Stopped {
            // The wait doubles, so a sync that itself leaves a change behind cannot go on without end.
            let wait = CHANGE_DELAY.saturating_mul(2_u32.saturating_pow(self.changed_meanwhile));
            self.changed_meanwhile = self.changed_meanwhile.saturating_add(1);
            self.change_at = Some(now + wait.min(PERIOD));
        }
        let wait = match ending {
            Ending::Synced => {
                self.failures = 0;
                PERIOD
            }
            Ending::Stopped => {
                self.synced_at = None;
                PERIOD
            }
            Ending::Failed => {
                self.synced_at = None;
                let doubled = FIRST_RETRY.saturating_mul(2_u32.saturating_pow(self.failures));
                self.failures = self.failures.saturating_add(1);
                doubled.min(LONGEST_RETRY)
            }
        };
        self.next_at = Some(now + wait);
    }
}

/// The newest change that is waiting to be sent, 0 for none, and whether one was made at or after
/// `since`. Groups that the person may not edit, or has left, are left out, and so is My Library
/// unless the API key may change it (`my_library`).
fn unsent_changes(db: &dyn SqlBackend, since: Option<&str>, my_library: bool) -> (i64, bool) {
    let since = since.map_or(SqlValue::Null, |at| SqlValue::Text(at.to_owned()));
    let rows = db.query_rows(
        "SELECT coalesce(max(seq), 0) AS newest, coalesce(max(at >= ?), 0) AS changed
         FROM sync_outbox WHERE library_id IN (SELECT id FROM libraries WHERE editable = 1 AND removed = 0)
         AND (library_id <> 1 OR ?)",
        &[since, SqlValue::Integer(i64::from(my_library))],
    );
    let Ok(rows) = rows else {
        return (0, false);
    };
    rows.first().map_or((0, false), |row| {
        (
            row.get_i64("newest").unwrap_or(0),
            row.get_i64("changed").unwrap_or(0) != 0,
        )
    })
}

/// The live connection to zotero.org. It stays here when zotero.org refuses the key, so that the same
/// key is not tried again.
pub(super) struct Live {
    user_id: i64,
    key: String,
    updates: LiveUpdates,
}

impl std::fmt::Debug for Live {
    /// Leaves the key out, so it cannot reach a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live").field("user_id", &self.user_id).finish_non_exhaustive()
    }
}

/// Whether zotero.org reports a version of a library that this one does not have yet. The version
/// after Zinc's own changes is known, so they start no sync. The one after an uploaded file is not, so
/// one more sync follows.
fn is_news(db: &dyn SqlBackend, user_id: i64, topic: &str, version: i64) -> bool {
    let number = |prefix| topic.strip_prefix(prefix).and_then(|id: &str| id.parse::<i64>().ok());
    let library = if number("/users/") == Some(user_id) {
        Some(USER_LIBRARY)
    } else {
        number("/groups/")
            .and_then(|id| library_by_group_id(db, id).ok().flatten())
            .filter(|group| !group.removed)
            .map(|group| group.id)
    };
    library
        .and_then(|id| web_versions(db, id).ok())
        .is_some_and(|known| version > known.pull.max(known.write))
}

/// The time in the form the queue of unsent changes uses.
fn library_clock(db: &dyn SqlBackend) -> Option<String> {
    let rows = db
        .query_rows("SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now') AS at", &[])
        .ok()?;
    rows.first()?.get_str("at").map(str::to_owned)
}

impl AppState {
    /// Start an automatic sync if one is due. Call it every second or so while the main window's
    /// library is open; it does nothing unless "Sync automatically" is on.
    pub fn poll_automatic_sync(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        if self.web_sync.running || !self.web_sync.schedule.check_due(now) {
            return;
        }
        if !self.syncs_automatically() {
            self.web_sync.live = None;
            return;
        }
        if !std::mem::replace(&mut self.web_sync.looked_for_conflicts, true) {
            self.show_conflicts_of_last_quit(cx);
        }
        let account = self.zotero_sync_account();
        self.read_live_news(account.user_id, now);
        if let Some(newest) = self.newest_unsent_change() {
            self.web_sync.schedule.note_changes(newest, now);
        }
        if !self.web_sync.schedule.sync_due(now) {
            return;
        }
        let problem = match self.zotero_api_key() {
            // The account is linked, so the key was there: for example, the keychain is locked.
            None => Some(WebSyncError::new(
                WebSyncErrorKind::NotSignedIn,
                zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrReadKey).as_str(),
                Some(zn_i18n::t(zn_i18n::MsgId::StateWebSyncErrUnlockKeychain).as_str()),
            )),
            Some(key) => {
                self.follow_live(account.user_id, &key);
                let config = self.web_sync_config(key);
                match precheck(&config, &self.db_path, self.is_demo) {
                    Err(error) => Some(error),
                    Ok(()) if self.begin_web_sync(config, true, cx) => return,
                    Ok(()) => self.web_sync.last_error.clone(),
                }
            }
        };
        if let Some(error) = problem {
            self.web_sync.problem = Some(error.to_string());
            self.sync_status = SyncState::Error(error.to_string());
            self.web_sync.last_error = Some(error);
        }
        self.plan_next_sync(Ending::Failed, cx);
        cx.notify();
    }

    /// 0 for none, and `None` when this computer does not send changes.
    fn newest_unsent_change(&self) -> Option<i64> {
        let account = self.zotero_sync_account();
        (account.settings.push && (account.can_write || account.writable_groups > 0))
            .then(|| unsent_changes(&*self.db, None, account.can_write).0)
    }

    /// Zinc is about to quit: whether [`Self::sync_before_quit`] has something to do. After a failed sync there is most
    /// likely no network, so it does not try again.
    pub fn should_sync_before_quit(&self) -> bool {
        self.syncs_automatically()
            && self.newest_unsent_change().is_some_and(|newest| {
                self.web_sync.running || (newest > 0 && self.web_sync.schedule.failures == 0)
            })
    }

    /// Send the changes that still wait for [`CHANGE_DELAY`]. Says whether a sync runs, so that quitting can wait for its
    /// end. `tried` is the newest change that was sent this way, 0 at first: one that zotero.org refuses is not sent again.
    pub fn sync_before_quit(&mut self, tried: &mut i64, cx: &mut Context<Self>) -> bool {
        self.web_sync.looked_for_conflicts = true;
        if self.web_sync.running || self.web_sync.schedule.failures > 0 {
            return self.web_sync.running;
        }
        let newest = self.newest_unsent_change().unwrap_or(0);
        if newest > *tried {
            *tried = newest;
            self.web_sync.schedule.checked_at = None;
            self.web_sync.schedule.next_at = Some(cx.background_executor().now());
            self.poll_automatic_sync(cx);
        }
        self.web_sync.running
    }

    /// The window is gone, so the conflicts of the sync that [`Self::sync_before_quit`] waits for are shown at the next
    /// start. `false`: an earlier note says so already.
    pub fn show_conflicts_at_next_start(&mut self) -> bool {
        let new = matches!(get_state(&*self.db, CONFLICTS_SEEN), Ok(None));
        if new {
            self.note_conflicts_seen(Some(&self.web_sync.newest_conflict_before.to_string()));
        }
        new
    }

    /// The person opened Zinc again before [`Self::sync_before_quit`] was through, so it does not quit, and the window
    /// shows the conflicts. `noted` is what [`Self::show_conflicts_at_next_start`] said.
    pub fn stays_after_all(&mut self, noted: bool) {
        if noted {
            self.note_conflicts_seen(None);
        } else {
            self.web_sync.looked_for_conflicts = false;
        }
    }

    fn note_conflicts_seen(&self, newest: Option<&str>) {
        if let Err(error) = set_state(&*self.db, CONFLICTS_SEEN, newest) {
            eprintln!("zinc-gpui: could not note which conflicts were shown: {error}");
        }
        self.services.acknowledge_db_self_write();
    }

    /// The sync before the last quit ran without a window: ask now about the conflicts it found.
    fn show_conflicts_of_last_quit(&mut self, cx: &mut Context<Self>) {
        let Ok(Some(seen)) = get_state(&*self.db, CONFLICTS_SEEN) else {
            return;
        };
        self.note_conflicts_seen(None);
        let Ok(seen) = seen.parse() else { return };
        let conflicts = load_sync_conflicts_since(&*self.db, seen, USER_LIBRARY);
        if conflicts.is_empty() {
            return;
        }
        for conflict in &conflicts {
            self.services.push_sync_conflict(conflict.clone());
        }
        self.sync_conflicts = self.services.sync_conflicts();
        let text = describe_summary(&FullSyncSummary { conflicts, ..Default::default() });
        self.toast(zn_i18n::t(zn_i18n::MsgId::StateWebSyncLibrarySynced).to_string(), Some(text), ToastKind::Info, cx);
    }

    /// Listen for changes on zotero.org, unless Zinc does so already with this key.
    fn follow_live(&mut self, user_id: i64, key: &str) {
        // Tests replace the network.
        if self.web_sync.live.as_ref().is_some_and(|live| live.key == key) || self.web_sync.http_hook.is_some() {
            return;
        }
        // Without it, the regular syncs go on.
        self.web_sync.live = LiveUpdates::start(ZOTERO_STREAM, key.to_owned(), self.window_news())
            .ok()
            .map(|updates| Live { user_id, key: key.to_owned(), updates });
    }

    fn read_live_news(&mut self, user_id: i64, now: Instant) {
        let Some(live) = &self.web_sync.live else {
            return;
        };
        // The next sync connects for the other account.
        if live.user_id != user_id {
            self.web_sync.live = None;
            return;
        }
        for news in live.updates.take() {
            match news {
                LiveNews::Listening => self.web_sync.schedule.listening(now, SystemTime::now()),
                LiveNews::LibrariesChanged => self.web_sync.schedule.reported(now),
                LiveNews::Changed { topic, version } => {
                    if is_news(&*self.db, user_id, &topic, version) {
                        self.web_sync.schedule.reported(now);
                    }
                }
            }
        }
    }

    /// Sync soon, because the person came back to Zinc from another program.
    pub fn sync_after_return(&mut self, cx: &Context<Self>) {
        let now = cx.background_executor().now();
        self.web_sync.schedule.returned(now, SystemTime::now());
        // A window that nobody used looks for work only every few seconds.
        self.window_news().raise();
    }

    /// Whether this library follows its zotero.org account without being asked.
    fn syncs_automatically(&self) -> bool {
        let account = self.zotero_sync_account();
        if !account.settings.automatically
            || !account.key_set
            || account.user_id <= 0
            || self.is_demo
            || self.is_standalone_bib()
        {
            return false;
        }
        // The account belongs to this computer, not to one library. Only a library that was synced
        // with it before goes on by itself, so opening another one never mixes the two. The version
        // is saved once everything was received, so a first sync that was stopped does not go on.
        let number = |name| {
            let value = get_state(&*self.db, name).ok().flatten()?;
            value.trim().parse::<i64>().ok()
        };
        matches!(sync_mode(&*self.db), Ok(SyncModeName::ZoteroOrg))
            && number("web_user_id") == Some(account.user_id)
            && number("web_library_version").is_some()
            && self.first_sync_is_accepted(SyncPartner::ZoteroOrg)
    }

    pub(super) fn note_sync_start(&mut self) {
        let clock = library_clock(&*self.db);
        self.web_sync.schedule.started(clock);
    }

    /// Plan the next automatic sync after one ended, whoever started it.
    pub(super) fn plan_next_sync(&mut self, ending: Ending, cx: &Context<Self>) {
        let started = self.web_sync.schedule.sync_started.take();
        let can_write = self.zotero_sync_account().can_write;
        let (newest, changed) = unsent_changes(&*self.db, started.as_deref(), can_write);
        let now = cx.background_executor().now();
        self.web_sync.schedule.finished(ending, newest, changed, now);
        self.web_sync.schedule.synced_at = (ending == Ending::Synced).then(SystemTime::now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    /// A schedule whose last sync succeeded at the returned time.
    fn synced() -> (Schedule, Instant) {
        let now = Instant::now();
        let mut schedule = Schedule::default();
        schedule.check_due(now);
        schedule.finished(Ending::Synced, 0, false, now);
        (schedule, now)
    }

    #[test]
    fn a_change_in_a_group_counts_when_it_can_be_sent() {
        let db = zn_db::db::rusqlite_backend::RusqliteBackend::open_library(":memory:").unwrap();
        db.execute(
            "INSERT INTO libraries(id, type, group_id, name, editable, removed)
             VALUES(2, 'group', 10, 'Lab', 1, 0), (3, 'group', 11, 'Read-only', 0, 0), (4, 'group', 12, 'Left', 1, 1)",
            &[],
        )
        .unwrap();
        for (library, my_library, counts) in
            [(3, true, false), (4, true, false), (2, false, true), (1, true, true), (1, false, false)]
        {
            db.execute("DELETE FROM sync_outbox", &[]).unwrap();
            db.execute(
                &format!("INSERT INTO sync_outbox(type, key, op, library_id) VALUES('item', 'ITEM0001', 'upsert', {library})"),
                &[],
            )
            .unwrap();
            assert_eq!(unsent_changes(&db, None, my_library).0 > 0, counts, "library {library}");
        }
    }

    #[test]
    fn the_first_sync_waits_for_the_window() {
        let now = Instant::now();
        let mut schedule = Schedule::default();
        assert!(schedule.check_due(now));
        assert!(!schedule.sync_due(now));
        assert!(!schedule.check_due(now + SECOND), "the library is not read at every poll");
        assert!(schedule.check_due(now + CHECK_INTERVAL));
        assert!(!schedule.sync_due(now + START_DELAY - SECOND));
        assert!(schedule.sync_due(now + START_DELAY));
    }

    #[test]
    fn a_change_is_sent_once_nothing_changes_any_more() {
        let (mut schedule, now) = synced();
        schedule.note_changes(1, now);
        schedule.note_changes(2, now + 8 * SECOND);
        schedule.note_changes(2, now + 10 * SECOND);
        assert!(!schedule.sync_due(now + CHANGE_DELAY), "the second change came later");
        assert!(schedule.sync_due(now + 8 * SECOND + CHANGE_DELAY));

        // The queue was emptied, so the next change has a lower number than the last one.
        schedule.finished(Ending::Synced, 0, false, now);
        schedule.note_changes(1, now);
        assert!(schedule.sync_due(now + CHANGE_DELAY));
    }

    #[test]
    fn a_change_that_stays_in_the_queue_starts_no_further_sync() {
        let (mut schedule, now) = synced();
        schedule.note_changes(7, now);
        schedule.finished(Ending::Synced, 7, false, now);
        schedule.note_changes(7, now + SECOND);
        assert!(!schedule.sync_due(now + PERIOD - SECOND));
        assert!(schedule.sync_due(now + PERIOD));
    }

    #[test]
    fn a_change_made_during_a_sync_gets_another_sync_later_each_time() {
        let (mut schedule, now) = synced();
        for wait in [10, 20, 40, 80, 160, 300, 300] {
            schedule.finished(Ending::Synced, 1, true, now);
            assert!(!schedule.sync_due(now + (wait - 1) * SECOND), "{wait} seconds");
            assert!(schedule.sync_due(now + wait * SECOND), "{wait} seconds");
        }
        schedule.finished(Ending::Synced, 0, false, now);
        schedule.finished(Ending::Synced, 1, true, now);
        assert!(schedule.sync_due(now + CHANGE_DELAY));
    }

    #[test]
    fn failures_wait_longer_each_time_until_one_succeeds() {
        let (mut schedule, now) = synced();
        for minutes in [1, 2, 4, 8, 16, 30, 30] {
            schedule.finished(Ending::Failed, 0, false, now);
            schedule.note_changes(0, now);
            schedule.note_changes(1, now);
            let wait = minutes * 60 * SECOND;
            assert!(!schedule.sync_due(now + wait - SECOND), "{minutes} minutes");
            assert!(schedule.sync_due(now + wait), "{minutes} minutes");
        }
        schedule.finished(Ending::Synced, 0, false, now);
        schedule.finished(Ending::Failed, 0, false, now);
        assert!(schedule.sync_due(now + FIRST_RETRY));

        // Sync Now starts over too.
        schedule.finished(Ending::Failed, 0, false, now);
        schedule.reset();
        schedule.finished(Ending::Failed, 0, false, now);
        assert!(schedule.sync_due(now + FIRST_RETRY));
    }

    #[test]
    fn nothing_is_sent_before_the_time_zotero_asked_for() {
        let (mut schedule, now) = synced();
        schedule.wait_for_server(2 * PERIOD, now);
        schedule.wait_for_server(SECOND, now);
        schedule.note_changes(1, now);
        assert!(!schedule.sync_due(now + 2 * PERIOD - SECOND));
        assert!(schedule.sync_due(now + 2 * PERIOD));

        schedule.wait_for_server(Duration::MAX, now);
        assert!(schedule.sync_due(now + LONGEST_SERVER_WAIT));
    }

    #[test]
    fn coming_back_starts_a_sync_unless_one_just_ended() {
        let (mut schedule, now) = synced();
        let ended = SystemTime::now();
        schedule.synced_at = Some(ended);
        schedule.returned(now, ended + RETURN_INTERVAL - SECOND);
        assert!(!schedule.sync_due(now), "the last sync was moments ago");
        // The other clock stands still while the computer sleeps.
        schedule.returned(now, ended + RETURN_INTERVAL);
        assert!(schedule.check_due(now) && schedule.sync_due(now));

        schedule.finished(Ending::Synced, 0, false, now);
        schedule.wait_for_server(PERIOD, now);
        schedule.returned(now, ended + RETURN_INTERVAL);
        assert!(!schedule.sync_due(now), "zotero.org asked for a pause");

        // The start, a failed sync and a stopped one.
        for ending in [None, Some(Ending::Failed), Some(Ending::Stopped)] {
            let mut schedule = Schedule::default();
            schedule.check_due(now);
            if let Some(ending) = ending {
                schedule.synced_at = Some(ended);
                schedule.finished(ending, 0, false, now);
            }
            schedule.returned(now, ended + RETURN_INTERVAL);
            assert!(!schedule.sync_due(now), "{ending:?}");
        }
    }

    #[test]
    fn only_a_version_that_is_not_here_yet_is_news() {
        let db = zn_db::db::rusqlite_backend::RusqliteBackend::open_library(":memory:").unwrap();
        db.execute_batch(
            "INSERT INTO libraries(id, type, group_id, name, editable, removed, web_version, web_write_version)
             VALUES(2, 'group', 10, 'Lab', 1, 0, 5, 7), (3, 'group', 11, 'Left', 1, 1, 0, 0);",
        )
        .unwrap();
        zn_sync::websync::library::set_web_versions(&db, 1, Some(20), Some(22)).unwrap();
        for (topic, version, news) in [
            ("/users/42", 23, true),
            ("/users/42", 22, false),
            ("/users/43", 99, false),
            ("/groups/10", 8, true),
            ("/groups/10", 7, false),
            ("/groups/11", 9, false),
            ("/groups/12", 9, false),
            ("/groups/", 9, false),
            ("styles", 9, false),
        ] {
            assert_eq!(is_news(&db, 42, topic, version), news, "{topic} {version}");
        }
    }

    #[test]
    fn a_reported_change_starts_a_sync_but_not_during_a_pause() {
        let (mut schedule, now) = synced();
        schedule.synced_at = Some(SystemTime::now());
        schedule.reported(now);
        assert!(schedule.sync_due(now));
        schedule.wait_for_server(PERIOD, now);
        assert!(!schedule.sync_due(now));
    }

    #[test]
    fn a_reported_change_waits_for_the_next_try_while_syncs_fail() {
        let (mut schedule, now) = synced();
        schedule.synced_at = Some(SystemTime::now());
        schedule.finished(Ending::Failed, 0, false, now);
        schedule.reported(now);
        schedule.listening(now, SystemTime::now());
        assert!(!schedule.sync_due(now + FIRST_RETRY - SECOND));
        assert!(schedule.sync_due(now + FIRST_RETRY));
    }

    #[test]
    fn a_new_connection_syncs_once_the_last_sync_is_a_minute_old() {
        let (mut schedule, now) = synced();
        let ended = SystemTime::now();
        schedule.synced_at = Some(ended);
        schedule.listening(now, ended + 20 * SECOND);
        assert!(!schedule.sync_due(now + 39 * SECOND));
        assert!(schedule.sync_due(now + 40 * SECOND));
        schedule.listening(now, ended + PERIOD);
        assert!(schedule.sync_due(now));
    }

    /// Proven for a model in `docs/spikes/verus-zn-sync/triggers.rs` (B1).
    #[gpui::test]
    fn no_sync_starts_next_to_a_running_one(cx: &mut gpui::TestAppContext) {
        use std::sync::{Arc, Mutex, mpsc};

        use gpui::AppContext as _;
        use zn_base::error::{CoreError, CoreResult};
        use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
        use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

        use crate::backend::sync_account::{MemoryZoteroKeyStore, sync_account_path};

        /// The first request waits, and then there is no network.
        struct Held(Mutex<mpsc::Receiver<()>>);
        impl HttpBackend for Held {
            fn send(&self, _: HttpRequest) -> CoreResult<HttpResponse> {
                let _ = self.0.lock().unwrap().recv();
                Err(CoreError::Io("no network".to_owned()))
            }
        }

        let fixture = TempLibraryFixture::empty("one-sync-at-a-time").unwrap();
        let _env = EnvIsolationGuard::enter(Some(&fixture));
        let account = sync_account_path(false).unwrap();
        std::fs::create_dir_all(account.parent().unwrap()).unwrap();
        std::fs::write(account, r#"{ "userId": 42, "canWrite": true }"#).unwrap();
        let db = fixture.open_db().unwrap();
        db.execute_batch(
            "INSERT OR REPLACE INTO sync_state(name, value) VALUES
             ('mode', 'zotero-org'), ('web_user_id', '42'), ('web_library_version', '1'), ('first_sync_accepted:zotero_org', '1')",
        )
        .unwrap();
        let path = fixture.db_path_str().unwrap().to_owned();
        let state = cx.update(|cx| cx.new(|_| AppState::open_with_backend(Box::new(db), path, false, false).unwrap()));
        let (release, held) = mpsc::channel();
        state.update(cx, |st, cx| {
            st.set_zotero_key_store(Arc::new(MemoryZoteroKeyStore::new(Some("key".to_owned()))));
            st.web_sync.http_hook = Some(Arc::new(Held(Mutex::new(held))));
            st.poll_automatic_sync(cx);
            assert!(!st.web_sync.running, "not before the window is there");
        });
        cx.executor().advance_clock(START_DELAY);
        state.update(cx, |st, cx| {
            st.poll_automatic_sync(cx);
            assert_eq!((st.web_sync.running, st.web_sync.generation), (true, 1));
            for _ in 0..3 {
                st.web_sync.schedule.checked_at = None;
                st.web_sync.schedule.next_at = Some(cx.background_executor().now());
                st.poll_automatic_sync(cx);
                assert!(!st.start_web_sync(st.web_sync_config("key"), cx), "Sync now");
            }
            assert_eq!((st.web_sync.running, st.web_sync.generation), (true, 1), "still the first sync");
        });
        drop(release);
        let end = Instant::now() + Duration::from_secs(20);
        while cx.read(|cx| state.read(cx).web_sync.running) {
            assert!(Instant::now() < end, "the sync ends");
            std::thread::sleep(Duration::from_millis(5));
            cx.executor().advance_clock(Duration::from_millis(200));
            cx.run_until_parked();
        }
    }

    /// Proven for a model in `docs/spikes/verus-zn-sync/triggers.rs` (B2, B3).
    #[test]
    fn no_mix_of_triggers_puts_the_next_sync_off() {
        let mut random = 7919_u64;
        let mut pick = |n: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random >> 33) % n
        };
        let mut counts = [0; 2];
        for _ in 0..200 {
            let (mut now, mut clock) = (Instant::now(), SystemTime::now());
            let mut schedule = Schedule::default();
            schedule.check_due(now);
            // When the sync has to come at the latest, but for a pause that zotero.org asked for.
            let mut latest = now + LONGEST_RETRY;
            for _ in 0..200 {
                let time = Duration::from_secs(pick(90));
                now += time;
                clock = if pick(20) == 0 { clock - 2 * PERIOD } else { clock + time };
                match pick(8) {
                    0 | 1 => {
                        schedule.returned(now, clock);
                        let paused = schedule.server_wait_until.is_some_and(|until| until > now);
                        // Also when the clock of the computer was set back meanwhile.
                        let long_ago = schedule.synced_at.is_some_and(|at| clock < at || clock >= at + RETURN_INTERVAL);
                        assert!(paused || !long_ago || schedule.sync_due(now), "coming back starts a sync");
                    }
                    2 => schedule.reported(now),
                    3 => schedule.listening(now, clock),
                    4 => schedule.note_changes(i64::try_from(pick(9)).unwrap(), now),
                    5 if pick(9) == 0 => schedule.wait_for_server(Duration::from_secs(pick(900)), now),
                    _ => {}
                }
                let paused = schedule.server_wait_until.is_some_and(|until| until > now);
                assert!(paused || now < latest || schedule.sync_due(now));
                if !schedule.check_due(now) || !schedule.sync_due(now) {
                    continue;
                }
                counts[usize::from(now >= latest)] += 1;
                schedule.started(None);
                let ending = [Ending::Synced, Ending::Synced, Ending::Stopped, Ending::Failed][usize::try_from(pick(4)).unwrap()];
                schedule.finished(ending, 0, pick(3) == 0, now);
                schedule.synced_at = (ending == Ending::Synced).then_some(clock);
                latest = now + if ending == Ending::Failed { LONGEST_RETRY } else { PERIOD };
            }
        }
        assert!(counts.iter().all(|n| *n > 100), "early and late syncs: {counts:?}");
    }

    #[test]
    fn stopping_a_sync_waits_for_the_next_regular_one() {
        let (mut schedule, now) = synced();
        for changed in [false, true] {
            schedule.finished(Ending::Stopped, 1, changed, now);
            schedule.note_changes(1, now);
            assert!(!schedule.sync_due(now + PERIOD - SECOND));
            assert!(schedule.sync_due(now + PERIOD));
        }
    }
}
