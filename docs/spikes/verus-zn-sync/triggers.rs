//! Proofs for what starts a sync with zotero.org: the timer, a change made here, coming
//! back to Zinc, a report by zotero.org, and "Sync now".
//!
//!   verus docs/spikes/verus-zn-sync/triggers.rs
//!
//! Modelled code. `U` is `gpui-rs/crates/zn-ui-state/src/backend`:
//!   U/web_sync/automatic.rs  `Schedule`, `poll_automatic_sync`, `read_live_news`,
//!                            `is_news`, `sync_after_return`, `plan_next_sync`
//!   U/web_sync.rs            `start_web_sync`, `begin_web_sync`, `finish_web_sync`
//!   gpui-rs/crates/zn-http-fetch/src/live_updates.rs  `follow`, `listen`, `Shared::tell`
//!
//! Sections: A the schedule, B the app around it, C reports and versions, D the live
//! connection.
//!
//! ASSUMED, not proven here:
//!   - The window goes on calling `poll_automatic_sync`, also when nobody uses it.
//!   - A sync ends. It can take hours when there are many files (see the limits).
//!   - `Instant` never goes back. The clock of the computer may jump either way.
//!   - zotero.org reports a version only once it answers with it, and reports the
//!     changes of one library in their order.
//!   - What a pull changes here is not queued to be sent again. `convergence.rs` and
//!     the tests in `three_way` are about that.
//!   - The Rust code does what this model does. That link is tested, not proven, by the
//!     tests in `automatic.rs` and `live_updates.rs`.
//!
//! NOT in the model: `POST /api/websync/now` of the local HTTP interface, which starts a
//! sync of its own next to the one of the window, Zotero on this computer and the turns
//! the two take (`wait_for_turn`), and changes of the settings or the account.
//!
//! Times are whole seconds.
use vstd::arithmetic::power2::*;
use vstd::prelude::*;

verus! {

// ============================================================================
// A. The schedule (`Schedule` in automatic.rs)
// ============================================================================

pub spec const START_DELAY: nat = 5;
pub spec const CHECK_INTERVAL: nat = 2;
pub spec const CHANGE_DELAY: nat = 10;
pub spec const PERIOD: nat = 300;
pub spec const RETURN_INTERVAL: int = 60;
pub spec const FIRST_RETRY: nat = 60;
pub spec const LONGEST_RETRY: nat = 1800;
pub spec const LONGEST_SERVER_WAIT: nat = 86400;

pub struct Schedule {
    pub checked_at: Option<nat>,
    pub next_at: Option<nat>,
    /// By the clock of the computer, unlike the others.
    pub synced_at: Option<int>,
    pub change_at: Option<nat>,
    pub last_change: nat,
    pub failures: nat,
    pub server_wait_until: Option<nat>,
    pub changed_meanwhile: nat,
}

pub enum Ending {
    Synced,
    Stopped,
    Failed,
}

pub open spec fn new_schedule() -> Schedule {
    Schedule {
        checked_at: None, next_at: None, synced_at: None, change_at: None, last_change: 0,
        failures: 0, server_wait_until: None, changed_meanwhile: 0,
    }
}

pub open spec fn min(a: nat, b: nat) -> nat {
    if a <= b { a } else { b }
}

pub open spec fn max(a: nat, b: nat) -> nat {
    if a >= b { a } else { b }
}

pub open spec fn reached(at: Option<nat>, now: nat) -> bool {
    at is Some && at->0 <= now
}

pub open spec fn is_check_due(s: Schedule, now: nat) -> bool {
    s.checked_at is None || now >= s.checked_at->0 + CHECK_INTERVAL
}

/// `check_due`, which also plans the first sync.
pub open spec fn checked(s: Schedule, now: nat) -> Schedule {
    Schedule {
        next_at: if s.next_at is None { Some(now + START_DELAY) } else { s.next_at },
        checked_at: if is_check_due(s, now) { Some(now) } else { s.checked_at },
        ..s
    }
}

pub open spec fn note_changes(s: Schedule, newest: nat, now: nat) -> Schedule {
    Schedule {
        change_at: if newest > s.last_change { Some(now + CHANGE_DELAY) } else { s.change_at },
        last_change: newest,
        ..s
    }
}

pub open spec fn waits_for_server(s: Schedule, now: nat) -> bool {
    s.server_wait_until is Some && s.server_wait_until->0 > now
}

pub open spec fn sync_due(s: Schedule, now: nat) -> bool {
    !waits_for_server(s, now) && (reached(s.next_at, now) || s.failures == 0 && reached(s.change_at, now))
}

/// `clock.duration_since(synced_at)` is an error when the clock was set back.
pub open spec fn returned(s: Schedule, now: nat, clock: int) -> Schedule {
    if s.synced_at is None || 0 <= clock - s.synced_at->0 < RETURN_INTERVAL || s.next_at is None {
        s
    } else {
        Schedule { next_at: Some(min(now, s.next_at->0)), checked_at: None, ..s }
    }
}

pub open spec fn reported(s: Schedule, now: nat) -> Schedule {
    if s.synced_at is Some { Schedule { next_at: Some(now), ..s } } else { s }
}

pub open spec fn listening(s: Schedule, now: nat, clock: int) -> Schedule {
    if s.synced_at is Some && s.next_at is Some {
        let since = if clock >= s.synced_at->0 { clock - s.synced_at->0 } else { 0 };
        let wait = if since >= RETURN_INTERVAL { 0 } else { (RETURN_INTERVAL - since) as nat };
        Schedule { next_at: Some(min(now + wait, s.next_at->0)), ..s }
    } else {
        s
    }
}

pub open spec fn reset(s: Schedule) -> Schedule {
    Schedule { failures: 0, next_at: None, ..s }
}

pub open spec fn wait_for_server(s: Schedule, wait: nat, now: nat) -> Schedule {
    let until = now + min(wait, LONGEST_SERVER_WAIT);
    Schedule {
        server_wait_until: Some(if s.server_wait_until is Some { max(s.server_wait_until->0, until) } else { until }),
        ..s
    }
}

pub open spec fn started(s: Schedule) -> Schedule {
    Schedule { change_at: None, ..s }
}

/// The wait doubles each time, up to a longest one.
pub open spec fn doubled(first: nat, times: nat, longest: nat) -> nat {
    min(first * pow2(times), longest)
}

/// `finished`, and `synced_at` as `plan_next_sync` sets it.
pub open spec fn finished(s: Schedule, ending: Ending, newest: nat, changed: bool, now: nat, clock: int) -> Schedule {
    let again = changed && !(ending is Stopped);
    Schedule {
        checked_at: s.checked_at,
        last_change: newest,
        change_at: if again { Some(now + doubled(CHANGE_DELAY, s.changed_meanwhile, PERIOD)) } else { None },
        changed_meanwhile: if !changed { 0 } else if again { s.changed_meanwhile + 1 } else { s.changed_meanwhile },
        failures: match ending {
            Ending::Synced => 0,
            Ending::Stopped => s.failures,
            Ending::Failed => s.failures + 1,
        },
        next_at: Some(now + match ending {
            Ending::Failed => doubled(FIRST_RETRY, s.failures, LONGEST_RETRY),
            _ => PERIOD,
        }),
        synced_at: if ending is Synced { Some(clock) } else { None },
        server_wait_until: s.server_wait_until,
    }
}

proof fn doubled_is_bounded(first: nat, times: nat, longest: nat)
    requires
        first <= longest,
    ensures
        first <= doubled(first, times, longest) <= longest,
        doubled(first, 0, longest) == first,
        doubled(first, times + 1, longest) == min(2 * doubled(first, times, longest), longest),
{
    lemma_pow2_pos(times);
    lemma_pow2_unfold(times + 1);
    lemma2_to64();
    assert(first * pow2(times) >= first) by (nonlinear_arith)
        requires
            pow2(times) > 0,
    ;
    assert(first * pow2(times + 1) == 2 * (first * pow2(times))) by (nonlinear_arith)
        requires
            pow2(times + 1) == 2 * pow2(times),
    ;
}

/// A1. No trigger puts a sync off that is due by the plan.
pub proof fn what_is_due_stays_due(s: Schedule, now: nat, later: nat, newest: nat, clock: int)
    requires
        reached(s.next_at, now),
        now <= later,
    ensures
        reached(checked(s, later).next_at, later),
        reached(note_changes(s, newest, later).next_at, later),
        reached(returned(s, later, clock).next_at, later),
        reached(reported(s, later).next_at, later),
        reached(listening(s, later, clock).next_at, later),
        reached(started(s).next_at, later),
{
}

/// A2. After a sync that worked, a report starts the next one at once. So does coming
/// back, unless the last sync ended less than a minute ago, and also when the clock was
/// set back. Unless zotero.org asked for a pause.
pub proof fn triggers_work_after_a_good_sync(s: Schedule, now: nat, clock: int)
    requires
        s.synced_at is Some,
        s.next_at is Some,
        !waits_for_server(s, now),
    ensures
        sync_due(reported(s, now), now),
        !(0 <= clock - s.synced_at->0 < RETURN_INTERVAL) ==> sync_due(returned(s, now, clock), now)
            && is_check_due(returned(s, now, clock), now),
{
}

/// A3. While syncs fail, and after one that was stopped, no trigger starts one. The plan stays.
pub proof fn triggers_wait_after_a_failure(s: Schedule, now: nat, clock: int)
    requires
        s.synced_at is None,
    ensures
        returned(s, now, clock) == s,
        reported(s, now) == s,
        listening(s, now, clock) == s,
{
}

pub open spec fn failed_often(s: Schedule, ends: Seq<(nat, int)>) -> Schedule
    decreases ends.len(),
{
    if ends.len() == 0 { s } else {
        finished(failed_often(s, ends.drop_last()), Ending::Failed, 0, false, ends.last().0, ends.last().1)
    }
}

/// A4. The n-th failure in a row waits a minute, then two, four, and so on up to half an hour.
pub proof fn failures_wait_longer_each_time(s: Schedule, ends: Seq<(nat, int)>)
    requires
        s.failures == 0,
        ends.len() > 0,
    ensures
        ({
            let t = failed_often(s, ends);
            let wait = doubled(60, (ends.len() - 1) as nat, 1800);
            t.next_at == Some(ends.last().0 + wait) && 60 <= wait <= 1800 && t.failures == ends.len()
        }),
    decreases ends.len(),
{
    doubled_is_bounded(60, (ends.len() - 1) as nat, 1800);
    if ends.len() > 1 {
        failures_wait_longer_each_time(s, ends.drop_last());
    }
}

// ============================================================================
// B. The app around the schedule
// ============================================================================

/// What `LiveUpdates` tells, after `is_news` has judged it (section C).
pub enum News {
    Listening,
    /// `LibrariesChanged`, or a version that is not here yet.
    New,
    /// A version that is here.
    Old,
}

pub struct App {
    pub s: Schedule,
    /// `WebSyncTracker::running`.
    pub running: bool,
    /// The sync threads that are alive.
    pub threads: nat,
    /// What nobody has read yet.
    pub news: Seq<News>,
    pub now: nat,
    pub clock: int,
    // Only for the proof; the code has nothing like these.
    /// When the plan was last made: a sync ended, or the first check after a start.
    pub since: nat,
    /// Syncs that were started, or could not start and count as failed.
    pub tries: nat,
}

pub enum Event {
    Time { seconds: nat, clock: int },
    /// `poll_automatic_sync`. `enabled` is `syncs_automatically`, `newest` the newest
    /// unsent change, and `starts` says whether the key can be read and a thread starts.
    Poll { enabled: bool, newest: nat, starts: bool },
    ComesBack,
    Told { news: News },
    /// `start_web_sync`. Its checks can refuse it before anything happens.
    SyncNow { allowed: bool, starts: bool },
    AskedToWait { seconds: nat },
    /// `finish_web_sync`: the last message of the thread.
    Ends { ending: Ending, newest: nat, changed: bool },
}

pub open spec fn read_news(s: Schedule, news: Seq<News>, now: nat, clock: int) -> Schedule
    decreases news.len(),
{
    if news.len() == 0 { s } else {
        let t = read_news(s, news.drop_last(), now, clock);
        match news.last() {
            News::Listening => listening(t, now, clock),
            News::New => reported(t, now),
            News::Old => t,
        }
    }
}

/// `begin_web_sync`.
pub open spec fn begun(a: App) -> App {
    App { s: started(a.s), running: true, threads: a.threads + 1, tries: a.tries + 1, ..a }
}

pub open spec fn after(a: App, e: Event) -> App {
    match e {
        Event::Time { seconds, clock } => App { now: a.now + seconds, clock, ..a },
        Event::Poll { enabled, newest, starts } => {
            let c = App {
                s: checked(a.s, a.now),
                since: if a.s.next_at is None { a.now } else { a.since },
                ..a
            };
            if a.running {
                a
            } else if !is_check_due(a.s, a.now) {
                c
            } else if !enabled {
                App { news: seq![], ..c }
            } else {
                let s = note_changes(read_news(c.s, a.news, a.now, a.clock), newest, a.now);
                let t = App { s, news: seq![], ..c };
                if !sync_due(s, a.now) {
                    t
                } else if starts {
                    begun(t)
                } else {
                    App {
                        s: finished(s, Ending::Failed, newest, false, a.now, a.clock),
                        since: a.now,
                        tries: a.tries + 1,
                        ..t
                    }
                }
            }
        },
        Event::ComesBack => App { s: returned(a.s, a.now, a.clock), ..a },
        Event::Told { news } => App { news: a.news.push(news), ..a },
        Event::SyncNow { allowed, starts } => if a.running || !allowed {
            a
        } else if starts {
            begun(App { s: reset(a.s), ..a })
        } else {
            App { s: reset(a.s), ..a }
        },
        Event::AskedToWait { seconds } => App { s: wait_for_server(a.s, seconds, a.now), ..a },
        Event::Ends { ending, newest, changed } => if !a.running { a } else {
            App {
                s: finished(a.s, ending, newest, changed, a.now, a.clock),
                running: false,
                threads: (a.threads - 1) as nat,
                since: a.now,
                ..a
            }
        },
    }
}

pub open spec fn history(a: App, events: Seq<Event>) -> App
    decreases events.len(),
{
    if events.len() == 0 { a } else { after(history(a, events.drop_last()), events.last()) }
}

pub open spec fn zinc_starts(now: nat, clock: int) -> App {
    App {
        s: new_schedule(), running: false, threads: 0, news: seq![], now, clock, since: now, tries: 0,
    }
}

pub open spec fn sound(a: App) -> bool {
    // One at a time.
    &&& a.threads == if a.running { 1nat } else { 0nat }
    &&& a.since <= a.now
    &&& a.s.checked_at is Some ==> a.s.checked_at->0 <= a.now
    // The plan is never further away than this.
    &&& a.s.next_at is Some ==> a.s.next_at->0 <= max(a.since + LONGEST_RETRY, a.now)
    &&& a.s.next_at is Some && a.s.synced_at is Some ==> a.s.next_at->0 <= max(a.since + PERIOD, a.now)
    &&& a.s.server_wait_until is Some ==> a.s.server_wait_until->0 <= a.now + LONGEST_SERVER_WAIT
}

proof fn read_news_only_brings_it_forward(s: Schedule, news: Seq<News>, now: nat, clock: int)
    requires
        s.next_at is Some,
    ensures
        ({
            let t = read_news(s, news, now, clock);
            &&& t.next_at is Some
            &&& t.next_at->0 <= max(s.next_at->0, now)
            &&& s.next_at->0 <= now ==> t.next_at->0 <= now
            &&& t == (Schedule { next_at: t.next_at, ..s })
        }),
    decreases news.len(),
{
    if news.len() > 0 {
        read_news_only_brings_it_forward(s, news.drop_last(), now, clock);
    }
}

pub proof fn sound_after(a: App, e: Event)
    requires
        sound(a),
    ensures
        sound(after(a, e)),
{
    doubled_is_bounded(FIRST_RETRY, a.s.failures, LONGEST_RETRY);
    if let Event::Poll { newest, .. } = e {
        let c = checked(a.s, a.now);
        read_news_only_brings_it_forward(c, a.news, a.now, a.clock);
        let s = note_changes(read_news(c, a.news, a.now, a.clock), newest, a.now);
        assert(s.failures == a.s.failures);
        assert(s.synced_at == a.s.synced_at);
    }
}

pub proof fn sound_for_ever(a: App, events: Seq<Event>)
    requires
        sound(a),
    ensures
        sound(history(a, events)),
    decreases events.len(),
{
    if events.len() > 0 {
        sound_for_ever(a, events.drop_last());
        sound_after(history(a, events.drop_last()), events.last());
    }
}

/// B1. Whatever happens in whatever order, the window never runs two syncs with
/// zotero.org at once. `three_way.rs` relies on this.
pub proof fn one_sync_at_a_time(events: Seq<Event>, now: nat, clock: int)
    ensures
        history(zinc_starts(now, clock), events).threads <= 1,
{
    sound_for_ever(zinc_starts(now, clock), events);
}

/// B2. No trigger is lost for good. Whatever happened since the last sync, the first look
/// at the library half an hour after it starts the next one, or five minutes after it if
/// it worked. Only a pause that zotero.org asked for comes first, and that ends within a day.
pub proof fn the_next_sync_always_comes(events: Seq<Event>, now: nat, clock: int, newest: nat, starts: bool)
    ensures
        ({
            let a = history(zinc_starts(now, clock), events);
            let b = after(a, Event::Poll { enabled: true, newest, starts });
            let wait = if a.s.synced_at is Some { PERIOD } else { LONGEST_RETRY };
            &&& !a.running && a.s.next_at is Some && a.now >= a.since + wait && is_check_due(a.s, a.now)
                && !waits_for_server(a.s, a.now) ==> b.tries == a.tries + 1
            &&& !a.running && a.s.next_at is None && is_check_due(a.s, a.now)
                ==> b.s.next_at is Some || b.tries == a.tries + 1
            &&& waits_for_server(a.s, a.now) ==> a.s.server_wait_until->0 <= a.now + 86400
        }),
{
    let a = history(zinc_starts(now, clock), events);
    sound_for_ever(zinc_starts(now, clock), events);
    let c = checked(a.s, a.now);
    read_news_only_brings_it_forward(c, a.news, a.now, a.clock);
}

/// What starts or ends a sync moves the plan. Nothing else does.
pub open spec fn is_a_trigger(e: Event) -> bool {
    e is Time || e is ComesBack || e is Told || e is AskedToWait || e is Poll
}

/// B2, the other half: triggers alone never move the start of that time.
pub proof fn triggers_do_not_restart_the_wait(a: App, events: Seq<Event>)
    requires
        sound(a),
        a.s.next_at is Some,
        forall|i: int| 0 <= i < events.len() ==> is_a_trigger(#[trigger] events[i]),
    ensures
        ({
            let b = history(a, events);
            b.s.next_at is Some && (b.tries == a.tries ==> b.since == a.since) && b.tries >= a.tries
        }),
    decreases events.len(),
{
    if events.len() > 0 {
        let rest = events.drop_last();
        assert forall|i: int| 0 <= i < rest.len() implies is_a_trigger(#[trigger] rest[i]) by {
            assert(rest[i] == events[i]);
        }
        triggers_do_not_restart_the_wait(a, rest);
        assert(is_a_trigger(events[events.len() - 1]));
        let b = history(a, rest);
        read_news_only_brings_it_forward(checked(b.s, b.now), b.news, b.now, b.clock);
    }
}

/// B3. The rule about the last minute. Coming back too early changes nothing, and the next
/// sync is then at most five minutes after the last one.
pub proof fn the_last_minute_puts_nothing_off(a: App)
    requires
        sound(a),
        a.s.synced_at is Some,
        a.s.next_at is Some,
        0 <= a.clock - a.s.synced_at->0 < RETURN_INTERVAL,
    ensures
        after(a, Event::ComesBack) == a,
        a.s.next_at->0 <= max(a.since + 300, a.now),
{
}

/// B4. A report that arrives during a sync waits for its end. If it is still news then, it
/// starts the next one at the first look at the library.
pub proof fn a_report_during_a_sync_is_kept(a: App, newest: nat, later: nat, clock: int, changed: bool)
    requires
        sound(a),
        a.running,
        !waits_for_server(a.s, a.now + later),
        a.s.checked_at is None || a.now + later >= a.s.checked_at->0 + CHECK_INTERVAL,
    ensures
        ({
            let told = after(a, Event::Told { news: News::New });
            let polled = after(told, Event::Poll { enabled: true, newest, starts: true });
            let ended = after(polled, Event::Ends { ending: Ending::Synced, newest, changed });
            let then = after(ended, Event::Time { seconds: later, clock });
            let b = after(then, Event::Poll { enabled: true, newest, starts: true });
            b.running && b.tries == a.tries + 1
        }),
{
    let told = after(a, Event::Told { news: News::New });
    let ended = after(told, Event::Ends { ending: Ending::Synced, newest, changed });
    let then = after(ended, Event::Time { seconds: later, clock });
    assert(told.news.last() is New);
    let c = checked(then.s, then.now);
    read_news_only_brings_it_forward(c, then.news.drop_last(), then.now, then.clock);
}

/// LIMIT of B4: coming back during a sync leaves no trace. The change that was made on
/// another computer after that sync had read the library waits for the next regular one,
/// five minutes after the end, unless zotero.org reports it.
pub proof fn limit_coming_back_during_a_sync_is_forgotten(a: App, later: nat, clock: int)
    requires
        sound(a),
        a.running,
        later < 300,
    ensures
        ({
            let end = Event::Ends { ending: Ending::Synced, newest: 0, changed: false };
            let b = after(after(a, Event::ComesBack), end);
            b.s.next_at == Some(a.now + 300) && !sync_due(b.s, a.now + later)
        }),
{
}

/// LIMIT: nothing starts while a sync runs, for however long it runs. Attachment files are
/// part of the sync, so with hours of downloads no change goes out or comes in for hours.
pub proof fn limit_a_long_sync_holds_everything_up(a: App, events: Seq<Event>)
    requires
        a.running,
        forall|i: int| 0 <= i < events.len() ==> !(#[trigger] events[i] is Ends),
    ensures
        history(a, events).running,
        history(a, events).tries == a.tries,
    decreases events.len(),
{
    if events.len() > 0 {
        let rest = events.drop_last();
        assert forall|i: int| 0 <= i < rest.len() implies !(#[trigger] rest[i] is Ends) by {
            assert(rest[i] == events[i]);
        }
        limit_a_long_sync_holds_everything_up(a, rest);
        assert(!(events[events.len() - 1] is Ends));
    }
}

/// B5. Without any trigger, a sync that worked and left nothing behind is followed by no
/// other until its five minutes are over.
pub proof fn without_news_nothing_starts(a: App, seconds: nat, clock: int, newest: nat)
    requires
        a.running,
        a.news.len() == 0,
        seconds < 300,
    ensures
        ({
            let ended = after(a, Event::Ends { ending: Ending::Synced, newest, changed: false });
            let later = after(ended, Event::Time { seconds, clock });
            after(later, Event::Poll { enabled: true, newest, starts: true }).tries == a.tries
        }),
{
    let ended = after(a, Event::Ends { ending: Ending::Synced, newest, changed: false });
    let later = after(ended, Event::Time { seconds, clock });
    assert(later.news =~= seq![]);
}

/// B6. A sync that leaves a change behind each time waits 10 seconds, then 20, and so on. From
/// the sixth time in a row that is no sooner than the regular one.
pub proof fn own_changes_slow_down(s: Schedule, newest: nat, now: nat, clock: int)
    ensures
        ({
            let t = finished(s, Ending::Synced, newest, true, now, clock);
            &&& t.changed_meanwhile == s.changed_meanwhile + 1
            &&& t.change_at == Some(now + doubled(10, s.changed_meanwhile, 300))
            &&& s.changed_meanwhile >= 5 ==> t.change_at->0 == t.next_at->0
        }),
{
    if s.changed_meanwhile >= 5 {
        lemma2_to64();
        if s.changed_meanwhile > 5 {
            lemma_pow2_strictly_increases(5, s.changed_meanwhile);
        }
        assert(10 * pow2(s.changed_meanwhile) >= 300);
    }
}

/// The assumptions above can be met: Zinc starts, syncs after five seconds, is told of a
/// change during the sync, and syncs again.
pub proof fn one_evening()
    ensures
        ({
            let look = Event::Poll { enabled: true, newest: 0, starts: true };
            let events = seq![
                look,
                Event::Time { seconds: 5, clock: 1005 },
                look,
                Event::Told { news: News::New },
                Event::Time { seconds: 20, clock: 1025 },
                Event::Ends { ending: Ending::Synced, newest: 0, changed: false },
                look,
            ];
            let a = history(zinc_starts(0, 1000), events);
            a.running && a.threads == 1 && a.tries == 2 && a.now == 25
        }),
{
    let look = Event::Poll { enabled: true, newest: 0, starts: true };
    let a0 = zinc_starts(0, 1000);
    let e = seq![
        look,
        Event::Time { seconds: 5, clock: 1005 },
        look,
        Event::Told { news: News::New },
        Event::Time { seconds: 20, clock: 1025 },
        Event::Ends { ending: Ending::Synced, newest: 0, changed: false },
        look,
    ];
    reveal_with_fuel(history, 8);
    reveal_with_fuel(read_news, 3);
    assert(e.drop_last().last() == e[5]);
    assert(e.drop_last().drop_last().last() == e[4]);
    assert(e.drop_last().drop_last().drop_last().last() == e[3]);
    assert(e.drop_last().drop_last().drop_last().drop_last().last() == e[2]);
    assert(e.drop_last().drop_last().drop_last().drop_last().drop_last().last() == e[1]);
    assert(e.drop_last().drop_last().drop_last().drop_last().drop_last().drop_last().last() == e[0]);
    let a1 = after(a0, e[0]);
    assert(a1.s.next_at == Some(5nat) && !a1.running && a1.news =~= seq![]);
    let a3 = after(after(a1, e[1]), e[2]);
    assert(a3.running && a3.threads == 1 && a3.news =~= seq![]);
    let a5 = after(after(a3, e[3]), e[4]);
    assert(a5.news =~= seq![News::New]);
    let a6 = after(a5, e[5]);
    assert(a6.s.next_at == Some(325nat) && a6.news.drop_last() =~= seq![]);
}

// ============================================================================
// C. Reports and versions (`is_news`)
// ============================================================================

pub enum Topic {
    User(int),
    Group(int),
    /// `styles` and whatever else the server names.
    Other,
}

/// Rows of `libraries`: the id here and whether the person has left the group.
pub struct GroupRow {
    pub id: int,
    pub removed: bool,
}

/// The library that a report is about. `rows` is by group id, which is UNIQUE.
pub open spec fn library_of(topic: Topic, user: int, rows: Map<int, GroupRow>) -> Option<int> {
    match topic {
        Topic::User(id) => if id == user { Some(1) } else { None },
        Topic::Group(id) => if rows.dom().contains(id) && !rows[id].removed { Some(rows[id].id) } else { None },
        Topic::Other => None,
    }
}

/// Different groups have different ids here, and none has the one of My Library.
pub open spec fn proper(rows: Map<int, GroupRow>) -> bool {
    &&& forall|g: int| #[trigger] rows.dom().contains(g) ==> rows[g].id != 1
    &&& forall|g: int, h: int| #[trigger] rows.dom().contains(g) && #[trigger] rows.dom().contains(h)
        && rows[g].id == rows[h].id ==> g == h
}

/// C1. A report is compared with the versions of the library it names, and of no other.
pub proof fn a_report_is_about_one_library(t: Topic, u: Topic, user: int, rows: Map<int, GroupRow>)
    requires
        proper(rows),
        library_of(t, user, rows) is Some,
        library_of(t, user, rows) == library_of(u, user, rows),
    ensures
        t == u,
        library_of(t, user, rows) == Some(1int) ==> t == Topic::User(user),
{
}

/// One library during syncs without anybody's changes.
pub struct Lib {
    /// Its version on zotero.org.
    pub there: nat,
    /// `web_versions`.
    pub pull: nat,
    pub write: nat,
    /// Whether there are changes and files here that are to be sent.
    pub edits: bool,
    pub files: bool,
}

/// `version > known.pull.max(known.write)`.
pub open spec fn is_news(l: Lib, version: nat) -> bool {
    version > max(l.pull, l.write)
}

/// A sync of the library that works: `pull_once`, `push_once`, and then the files.
/// `writes` and `uploads` say by how much each raises the version there. A push knows the
/// version after it, an upload does not.
pub open spec fn synced(l: Lib, writes: nat, uploads: nat) -> Lib {
    let sent = if l.edits { l.there + 1 + writes } else { l.there };
    Lib {
        there: if l.files { sent + 1 + uploads } else { sent },
        pull: l.there,
        write: sent,
        edits: false,
        files: false,
    }
}

/// C2. Zinc's own changes start no second sync: their report is no news. After an upload
/// one more sync follows, and its end is quiet.
pub proof fn own_changes_do_not_go_round(l: Lib, w1: nat, u1: nat, w2: nat, u2: nat)
    ensures
        ({
            let a = synced(l, w1, u1);
            let b = synced(a, w2, u2);
            &&& is_news(a, a.there) == l.files
            &&& !is_news(b, b.there)
            &&& b.there == a.there
        }),
{
}

/// The versions of all libraries, and a run in which only `ok` were synced.
pub open spec fn run_of(libs: spec_fn(int) -> Lib, ok: spec_fn(int) -> bool, writes: nat, uploads: nat) -> spec_fn(int) -> Lib {
    |l: int| if ok(l) { synced(libs(l), writes, uploads) } else { libs(l) }
}

pub struct Run {
    pub ok: spec_fn(int) -> bool,
    pub writes: nat,
    pub uploads: nat,
}

pub open spec fn runs_of(libs: spec_fn(int) -> Lib, runs: Seq<Run>) -> spec_fn(int) -> Lib
    decreases runs.len(),
{
    if runs.len() == 0 { libs } else {
        run_of(runs_of(libs, runs.drop_last()), runs.last().ok, runs.last().writes, runs.last().uploads)
    }
}

/// C3. With nobody else's changes, each library changes on zotero.org in at most one of any
/// number of syncs: the first one that gets through to it. A sync in which nothing changes
/// there is reported by nobody, so the reports and the syncs they start come to an end,
/// also when some groups fail every time.
pub proof fn each_library_changes_at_most_once(libs: spec_fn(int) -> Lib, runs: Seq<Run>, l: int, i: int, j: int)
    requires
        0 <= i < j < runs.len(),
        (runs_of(libs, runs.take(i + 1))(l)).there != (runs_of(libs, runs.take(i))(l)).there,
    ensures
        (runs_of(libs, runs.take(j + 1))(l)).there == (runs_of(libs, runs.take(j))(l)).there,
    decreases j,
{
    assert(runs.take(i + 1).drop_last() =~= runs.take(i));
    assert(runs.take(i + 1).last() == runs[i]);
    nothing_left_to_send(libs, runs, l, i + 1, j);
    assert(runs.take(j + 1).drop_last() =~= runs.take(j));
    assert(runs.take(j + 1).last() == runs[j]);
}

proof fn nothing_left_to_send(libs: spec_fn(int) -> Lib, runs: Seq<Run>, l: int, from: int, to: int)
    requires
        0 <= from <= to <= runs.len(),
        !(runs_of(libs, runs.take(from))(l)).edits,
        !(runs_of(libs, runs.take(from))(l)).files,
    ensures
        !(runs_of(libs, runs.take(to))(l)).edits,
        !(runs_of(libs, runs.take(to))(l)).files,
    decreases to,
{
    if from < to {
        nothing_left_to_send(libs, runs, l, from, to - 1);
        assert(runs.take(to).drop_last() =~= runs.take(to - 1));
    }
}

/// The libraries 0 to `n` that still have something to send.
pub open spec fn unsent(libs: spec_fn(int) -> Lib, n: nat) -> nat
    decreases n,
{
    if n == 0 { 0 } else {
        let l = libs(n - 1);
        unsent(libs, (n - 1) as nat) + if l.edits || l.files { 1nat } else { 0nat }
    }
}

pub open spec fn changes_something(libs: spec_fn(int) -> Lib, r: Run, n: nat) -> bool {
    exists|l: int| 0 <= l < n && (#[trigger] run_of(libs, r.ok, r.writes, r.uploads)(l)).there != libs(l).there
}

/// How many of these syncs change anything on zotero.org.
pub open spec fn that_change_something(libs: spec_fn(int) -> Lib, runs: Seq<Run>, n: nat) -> nat
    decreases runs.len(),
{
    if runs.len() == 0 { 0 } else {
        let rest = runs.drop_last();
        that_change_something(libs, rest, n)
            + if changes_something(runs_of(libs, rest), runs.last(), n) { 1nat } else { 0nat }
    }
}

/// C3, for the whole app: with `n` libraries, at most `n` of any number of syncs change
/// anything there. All others give zotero.org nothing to report.
pub proof fn own_changes_come_to_an_end(libs: spec_fn(int) -> Lib, runs: Seq<Run>, n: nat)
    ensures
        that_change_something(libs, runs, n) + unsent(runs_of(libs, runs), n) <= unsent(libs, n),
        unsent(libs, n) <= n,
    decreases runs.len(),
{
    at_most_all(libs, n);
    if runs.len() > 0 {
        let rest = runs.drop_last();
        own_changes_come_to_an_end(libs, rest, n);
        a_run_sends_what_it_changes(runs_of(libs, rest), runs.last(), n);
    }
}

proof fn at_most_all(libs: spec_fn(int) -> Lib, n: nat)
    ensures
        unsent(libs, n) <= n,
    decreases n,
{
    if n > 0 {
        at_most_all(libs, (n - 1) as nat);
    }
}

proof fn a_run_sends_what_it_changes(libs: spec_fn(int) -> Lib, r: Run, n: nat)
    ensures
        ({
            let t = run_of(libs, r.ok, r.writes, r.uploads);
            unsent(t, n) + (if changes_something(libs, r, n) { 1nat } else { 0nat }) <= unsent(libs, n)
        }),
    decreases n,
{
    if n > 0 {
        let m = (n - 1) as nat;
        a_run_sends_what_it_changes(libs, r, m);
        let t = run_of(libs, r.ok, r.writes, r.uploads);
        if changes_something(libs, r, n) && !changes_something(libs, r, m) {
            let l = choose|l: int| 0 <= l < n && (#[trigger] t(l)).there != libs(l).there;
            assert(l == n - 1);
        }
    }
}

/// What Zinc sends of its own without reading first.
pub enum Own {
    /// With `If-Unmodified-Since-Version`: refused unless Zinc knows the latest version.
    Write,
    /// The registration of an uploaded file has no such guard.
    Upload,
}

pub open spec fn sent(l: Lib, own: Seq<Own>) -> Lib
    decreases own.len(),
{
    if own.len() == 0 { l } else {
        let m = sent(l, own.drop_last());
        match own.last() {
            Own::Write => if m.write == m.there { Lib { there: m.there + 1, write: m.there + 1, ..m } } else { m },
            Own::Upload => Lib { there: m.there + 1, ..m },
        }
    }
}

/// C4. A change by someone else is never taken for Zinc's own, whatever Zinc sends
/// after it: the version Zinc knows does not go past a change it has not read.
pub proof fn a_change_by_others_stays_news(l: Lib, change: nat, own: Seq<Own>)
    requires
        l.pull < change <= l.there,
        l.write < change,
    ensures
        is_news(sent(l, own), change),
        sent(l, own).there >= change,
    decreases own.len(),
{
    if own.len() > 0 {
        a_change_by_others_stays_news(l, change, own.drop_last());
    }
}

/// LIMIT: a group that Zinc has not listed yet. Its report starts nothing. Zinc learns
/// of the group from `LibrariesChanged` or in the next regular sync.
pub proof fn limit_an_unknown_group_is_not_heard(group: int, user: int, rows: Map<int, GroupRow>)
    requires
        !rows.dom().contains(group),
    ensures
        library_of(Topic::Group(group), user, rows) is None,
{
}

/// LIMIT of the assumption that zotero.org answers with what it has reported. If its
/// answer is older, the report is used up and the change waits for the next regular sync.
pub proof fn limit_an_answer_older_than_the_report(before: nat, reported: nat, answer: nat)
    requires
        before <= answer < reported,
    ensures
        ({
            let l = Lib { there: answer, pull: before, write: before, edits: false, files: false };
            let t = synced(l, 0, 0);
            is_news(l, reported) && t.pull < reported && !is_news(t, t.there)
        }),
{
}

// ============================================================================
// D. The live connection (live_updates.rs)
// ============================================================================

/// `follow`: the wait after a connection that lasted this long, and the one kept for
/// the time after that.
pub open spec fn wait_after(wait: nat, lasted: nat) -> nat {
    if lasted >= 300 { 10 } else { wait }
}

pub open spec fn waits(lasted: Seq<nat>) -> nat
    decreases lasted.len(),
{
    if lasted.len() == 0 { 10 } else {
        min(2 * wait_after(waits(lasted.drop_last()), lasted.last()), 1800)
    }
}

/// D1. Between two connections Zinc waits at least 10 seconds and at most half an hour,
/// for any history of connections. So it always tries again, and never without a pause.
pub proof fn every_wait_has_its_bounds(lasted: Seq<nat>, last: nat)
    ensures
        10 <= wait_after(waits(lasted), last) <= 1800,
    decreases lasted.len(),
{
    if lasted.len() > 0 {
        every_wait_has_its_bounds(lasted.drop_last(), lasted.last());
    }
}

/// D2. While no connection lasts five minutes, each wait is twice the one before, up to half
/// an hour. One that lasted starts again at 10 seconds.
pub proof fn waits_double_until_one_lasts(lasted: Seq<nat>, last: nat)
    requires
        forall|i: int| 0 <= i < lasted.len() ==> #[trigger] lasted[i] < 300,
    ensures
        last < 300 ==> wait_after(waits(lasted), last) == doubled(10, lasted.len(), 1800),
        last >= 300 ==> wait_after(waits(lasted), last) == 10,
    decreases lasted.len(),
{
    lemma2_to64();
    if lasted.len() > 0 {
        let rest = lasted.drop_last();
        assert forall|i: int| 0 <= i < rest.len() implies #[trigger] rest[i] < 300 by {
            assert(rest[i] == lasted[i]);
        }
        assert(lasted[lasted.len() - 1] < 300);
        waits_double_until_one_lasts(rest, lasted.last());
        doubled_is_bounded(10, rest.len(), 1800);
    }
}

/// What `socket.read()` gives. A quiet minute is the time limit of the socket (`QUIET`).
pub enum Reading {
    Something,
    QuietMinute,
}

/// `listen`: whether it goes on, and `tested`, which says that a ping was sent.
pub open spec fn heard(tested: bool, r: Reading) -> Option<bool> {
    match r {
        Reading::Something => Some(false),
        Reading::QuietMinute => if tested { None } else { Some(true) },
    }
}

/// D3. A connection on which nothing arrives any more is given up after two minutes, and
/// one on which something arrives each minute never is.
pub proof fn a_dead_connection_is_given_up(tested: bool)
    ensures
        heard(tested, Reading::Something) == Some(false),
        heard(false, Reading::QuietMinute) is Some,
        heard(heard(false, Reading::QuietMinute)->0, Reading::QuietMinute) is None,
{
}

/// `Shared::tell` for reports: the latest one of each library stays.
pub open spec fn unread(told: Seq<(int, nat)>) -> Map<int, nat>
    decreases told.len(),
{
    if told.len() == 0 { Map::empty() } else {
        unread(told.drop_last()).insert(told.last().0, told.last().1)
    }
}

/// D4. However many reports arrive before Zinc reads them, there is one for each library
/// that was named: the last one, and with it the highest version when they come in order.
pub proof fn no_library_is_passed_over(told: Seq<(int, nat)>, i: int)
    requires
        0 <= i < told.len(),
        forall|a: int, b: int| 0 <= a <= b < told.len() && (#[trigger] told[a]).0 == (#[trigger] told[b]).0
            ==> told[a].1 <= told[b].1,
    ensures
        unread(told).dom().contains(told[i].0),
        unread(told)[told[i].0] >= told[i].1,
    decreases told.len(),
{
    let last = told.len() - 1;
    if told[i].0 != told[last].0 {
        let rest = told.drop_last();
        assert(rest[i] == told[i]);
        assert forall|a: int, b: int| 0 <= a <= b < rest.len() && (#[trigger] rest[a]).0 == (#[trigger] rest[b]).0
            implies rest[a].1 <= rest[b].1 by {
            assert(rest[a] == told[a] && rest[b] == told[b]);
        }
        no_library_is_passed_over(rest, i);
    } else {
        assert(told[i].1 <= told[last].1);
    }
}

/// LIMIT of D4: reports out of order. Someone changes the library to 12 while Zinc itself
/// makes it 11. If 12 is told before 11, only 11 is left, which Zinc knows, and the
/// change waits for the next regular sync.
pub proof fn limit_an_older_report_hides_a_newer_one()
    ensures
        ({
            let l = Lib { there: 12, pull: 10, write: 11, edits: false, files: false };
            let left = unread(seq![(1int, 12nat), (1int, 11nat)]);
            is_news(l, 12) && left[1] == 11 && !is_news(l, left[1])
        }),
{
    let told = seq![(1int, 12nat), (1int, 11nat)];
    assert(told.last() == (1int, 11nat));
}

/// D5. What happened while there was no connection. A new one brings `Listening`, and then a
/// sync starts within a minute if the last one worked, and else at the planned time (A3, B2).
/// A connection that breaks again and again starts no sync sooner than a minute after
/// the last one.
pub proof fn a_new_connection_catches_up(s: Schedule, now: nat, clock: int)
    requires
        s.synced_at is Some,
        s.next_at is Some,
        clock >= s.synced_at->0,
    ensures
        ({
            let t = listening(s, now, clock);
            &&& t.next_at->0 <= now + 60
            &&& t.next_at->0 < s.next_at->0 ==> t.next_at->0 >= now + 60 - (clock - s.synced_at->0)
        }),
{
}

/// The assumptions of the claims above can be met. After the first sync, coming back within a
/// minute changes nothing, and later it starts one. A library with a group and one that was
/// left. A change by others that Zinc has not read while it goes on writing and uploading.
pub proof fn the_assumptions_can_be_met()
    ensures
        ({
            let look = Event::Poll { enabled: true, newest: 0, starts: true };
            let a = history(zinc_starts(0, 1000), seq![
                look,
                Event::Time { seconds: 5, clock: 1005 },
                look,
                Event::Ends { ending: Ending::Synced, newest: 0, changed: false },
            ]);
            &&& sound(a) && !a.running
            &&& a.s.synced_at == Some(1005int) && a.s.next_at == Some(305nat)
            &&& after(a, Event::ComesBack) == a
            &&& sync_due(returned(a.s, 70, 1070), 70)
        }),
        ({
            let rows = map![
                100int => GroupRow { id: 2, removed: false },
                200int => GroupRow { id: 3, removed: true },
            ];
            &&& proper(rows)
            &&& library_of(Topic::User(42), 42, rows) == Some(1int)
            &&& library_of(Topic::Group(100), 42, rows) == Some(2int)
            &&& library_of(Topic::Group(200), 42, rows) is None
        }),
        ({
            let l = Lib { there: 12, pull: 10, write: 11, edits: true, files: true };
            sent(l, seq![Own::Upload, Own::Write]) == (Lib { there: 13, ..l })
        }),
{
    let look = Event::Poll { enabled: true, newest: 0, starts: true };
    let a0 = zinc_starts(0, 1000);
    let e = seq![
        look,
        Event::Time { seconds: 5, clock: 1005 },
        look,
        Event::Ends { ending: Ending::Synced, newest: 0, changed: false },
    ];
    reveal_with_fuel(history, 5);
    reveal_with_fuel(read_news, 2);
    assert(e.last() == e[3]);
    assert(e.drop_last().last() == e[2]);
    assert(e.drop_last().drop_last().last() == e[1]);
    assert(e.drop_last().drop_last().drop_last().last() == e[0]);
    let a1 = after(a0, e[0]);
    assert(a1.s.next_at == Some(5nat) && !a1.running && a1.news =~= seq![]);
    let a3 = after(after(a1, e[1]), e[2]);
    assert(a3.running && a3.news =~= seq![]);
    sound_for_ever(a0, e);
    let own = seq![Own::Upload, Own::Write];
    reveal_with_fuel(sent, 3);
    assert(own.last() == Own::Write);
    assert(own.drop_last().last() == Own::Upload);
}

fn main() {}

} // verus!
