//! What goes wrong around a sync: Zinc stops halfway, the disk is full, an answer never arrives,
//! someone edits at the same moment.
//!
//! After each of these the library must open undamaged, with nothing half done, and the next syncs
//! must still bring all three sides together without losing an edit.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_sync::websync::state::set_state;

use super::{USER, World, each_history, zotero_service, web_client};

/// The paper that gets the tag "meanwhile" from an edit during a sync.
pub const EDITED: &str = "ITEM0000";

pub fn error() -> CoreError {
    CoreError::Io("made up for the test".to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wire {
    NotSent,
    /// zotero.org did what was asked, but Zinc never hears of it.
    AnswerLost,
    AnswerCut,
    ServerError,
    EditElsewhere,
    /// Someone else makes the very change that Zinc is about to send.
    SameEditElsewhere,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Disk {
    NotWritten,
    /// Zotero's database has the changes, but Zinc stops before it can note that.
    StoppedAfter,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sql {
    /// One statement fails.
    Fails,
    /// One statement fails, and SQLite undoes the whole transaction, as on a full disk.
    DiskFull,
    /// From this statement on, the library cannot grow any more: SQLite's own error for a full disk.
    NoRoom,
    /// Zinc is gone from this statement on.
    Stops,
    /// The person edits a paper, through another connection.
    Edit,
}

#[derive(Default)]
struct Plan {
    wire: Cell<Option<(usize, Wire)>>,
    disk: Cell<Option<Disk>>,
}

/// What will go wrong outside Zinc's library.
#[derive(Clone, Default)]
pub struct Trouble(Rc<Plan>);

// SAFETY: every test uses its world on one thread; `HttpBackend` asks for this in name only.
unsafe impl Sync for Trouble {}

impl Trouble {
    /// Request number `n` from now on meets `what`.
    pub fn will(&self, n: usize, what: Wire) {
        self.0.wire.set(Some((n, what)));
    }

    pub fn will_not(&self) {
        self.0.wire.set(None);
    }

    pub fn at_request(&self) -> Option<Wire> {
        let (left, what) = self.0.wire.get()?;
        self.0.wire.set((left > 0).then(|| (left - 1, what)));
        (left == 0).then_some(what)
    }

    pub fn at_zotero_write(&self) -> Option<Disk> {
        self.0.disk.take()
    }
}

/// Zinc's library, in which statements can fail.
pub struct Library {
    db: RefCell<Option<RusqliteBackend>>,
    folder: Option<PathBuf>,
    plan: Cell<Option<(usize, Sql)>>,
    stopped: Cell<bool>,
    /// Print each statement, to look into one case.
    log: Cell<bool>,
}

impl Library {
    pub fn in_memory() -> Self {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        Self { db: RefCell::new(Some(db)), folder: None, plan: Cell::new(None), stopped: Cell::new(false), log: Cell::new(false) }
    }

    /// A library file, so that it can be opened again after Zinc stopped.
    pub fn in_file() -> Self {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let name = format!("zn-three-way-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        // Left by a test that was stopped, whose process had the same number.
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let mut library =
            Self { db: RefCell::new(None), folder: Some(folder), plan: Cell::new(None), stopped: Cell::new(false), log: Cell::new(false) };
        library.open();
        library
    }

    /// Statement number `n` from now on meets `what`.
    pub fn will(&self, n: usize, what: Sql) {
        self.plan.set(Some((n, what)));
    }

    pub fn will_not(&self) {
        self.plan.set(None);
    }

    pub fn is_file(&self) -> bool {
        self.folder.is_some()
    }

    fn path(&self) -> String {
        self.folder.as_ref().unwrap().join("library.sqlite").to_string_lossy().into_owned()
    }

    fn open(&mut self) {
        self.db.take();
        self.stopped.set(false);
        self.plan.set(None);
        self.db.replace(Some(RusqliteBackend::open_library(&self.path()).unwrap()));
    }

    /// Runs before every statement.
    fn step(&self) -> CoreResult<()> {
        if self.stopped.get() {
            return Err(error());
        }
        let Some((left, what)) = self.plan.get() else { return Ok(()) };
        if left > 0 {
            self.plan.set(Some((left - 1, what)));
            return Ok(());
        }
        if what == Sql::Edit {
            // While the sync writes, the edit has to wait for a later moment.
            if self.edit().is_ok() {
                self.plan.set(None);
            }
            return Ok(());
        }
        self.plan.set(None);
        if what == Sql::NoRoom {
            // SQLite does not go below the size it has.
            return self.db.borrow().as_ref().unwrap().execute_batch("PRAGMA max_page_count = 1");
        }
        if what == Sql::DiskFull {
            drop(self.db.borrow().as_ref().unwrap().execute_batch("ROLLBACK"));
        }
        self.stopped.set(what == Sql::Stops);
        Err(error())
    }

    fn edit(&self) -> CoreResult<()> {
        let other = RusqliteBackend::open_existing(&self.path())?;
        other.execute_batch("PRAGMA busy_timeout = 0")?;
        other.execute(
            "INSERT OR IGNORE INTO item_tags(item_key, tag) SELECT key, 'meanwhile' FROM items WHERE key = ?",
            &[SqlValue::Text(EDITED.to_owned())],
        )?;
        Ok(())
    }

    fn with<T>(&self, sql: &str, run: impl FnOnce(&RusqliteBackend) -> CoreResult<T>) -> CoreResult<T> {
        if self.log.get() {
            println!("{:?} {}", self.plan.get(), sql.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        self.step()?;
        run(self.db.borrow().as_ref().unwrap())
    }

    /// The file is sound and no sync left anything half done.
    ///
    /// Looks through a new connection: FTS5's part of `integrity_check` can use an index that this
    /// connection read before another one changed it.
    fn check(&self) {
        let fresh = RusqliteBackend::open_existing(&self.path()).unwrap();
        let all = |sql: &str| fresh.query_rows(sql, &[]).unwrap();
        let sound = all("PRAGMA integrity_check");
        assert_eq!(sound[0].at(0).and_then(SqlValue::as_str), Some("ok"), "{sound:?}");
        assert!(all("PRAGMA foreign_key_check").is_empty(), "foreign keys");
        // A flag left behind would keep every later edit from being sent.
        assert!(all("SELECT * FROM sync_flags").is_empty(), "edits are no longer noted");
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        self.db.take();
        if let Some(folder) = &self.folder {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

impl SqlBackend for Library {
    fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
        self.with(sql, |db| db.query_rows(sql, params))
    }

    fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
        self.with(sql, |db| db.execute(sql, params))
    }

    fn execute_batch(&self, sql: &str) -> CoreResult<()> {
        self.with(sql, |db| db.execute_batch(sql))
    }

    fn last_insert_rowid(&self) -> CoreResult<i64> {
        self.with("last_insert_rowid", RusqliteBackend::last_insert_rowid)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Fault {
    Sql(usize, Sql),
    Wire(usize, Wire),
    Disk(Disk),
}

#[derive(Clone, Copy, Debug)]
pub enum Route {
    ZoteroOrg,
    ReadZotero,
    ReadAndWriteZotero,
}

impl World {
    /// One sync during which `fault` happens, and then what a person sees next: Zinc, opened again
    /// when it had stopped. Returns whether the sync got as far as the fault.
    fn faulty_sync(&mut self, route: Route, fault: Fault) -> bool {
        match fault {
            Fault::Sql(n, what) => self.zinc.plan.set(Some((n, what))),
            Fault::Wire(n, what) => self.trouble.0.wire.set(Some((n, what))),
            Fault::Disk(what) => self.trouble.0.disk.set(Some(what)),
        }
        // Whether the sync reports the problem or repeats what failed is its own business.
        match route {
            Route::ZoteroOrg => drop(self.try_zotero_org()),
            Route::ReadZotero => drop(self.service.pull(&self.zinc)),
            Route::ReadAndWriteZotero => {
                drop(self.service.pull(&self.zinc));
                drop(self.service.push(&self.zinc));
            }
        }
        let happened = match fault {
            Fault::Sql(..) => self.zinc.plan.take().is_none(),
            Fault::Wire(..) => self.trouble.0.wire.take().is_none(),
            Fault::Disk(_) => self.trouble.0.disk.take().is_none(),
        };
        if self.zinc.stopped.get() {
            self.zinc.open();
            self.service = zotero_service(&self.zinc, &self.zotero, &self.trouble);
            self.client = web_client();
        }
        if matches!(fault, Fault::Sql(_, Sql::NoRoom)) {
            self.zinc.execute_batch("PRAGMA max_page_count = 1000000").unwrap();
        }
        self.zinc.check();
        // A failed write into Zotero pauses that route until the person presses "Sync now".
        set_state(&self.zinc, "paused", None).unwrap();
        happened
    }

    pub fn sync_with_trouble(&mut self) {
        let route = match self.pick(4) {
            0 => Route::ZoteroOrg,
            1 => Route::ReadZotero,
            2 => Route::ReadAndWriteZotero,
            _ => {
                self.trace(None, "Zotero's own sync");
                return self.zotero.borrow_mut().sync(&mut self.server.lock().unwrap());
            }
        };
        // Early statements and late ones; a sync has from a dozen to a few hundred.
        let reach = [20, 60, 200, 600][self.pick(4)];
        let n = self.pick(reach);
        let fault = match self.pick(8) {
            0 | 1 => Fault::Sql(n, Sql::Stops),
            2 => Fault::Sql(n, Sql::Fails),
            3 => Fault::Sql(n, [Sql::DiskFull, Sql::NoRoom][n % 2]),
            4 => Fault::Disk([Disk::NotWritten, Disk::StoppedAfter][n % 2]),
            _ => {
                let all = [Wire::NotSent, Wire::AnswerLost, Wire::AnswerCut, Wire::ServerError];
                Fault::Wire(self.pick(8), all[n % 4])
            }
        };
        self.trace(None, &format!("{route:?} {fault:?}"));
        self.faulty_sync(route, fault);
    }

    /// Changes on all three sides that no sync has seen yet, one of each kind.
    fn with_unsent_changes(account: Option<i64>) -> Self {
        let mut world = Self::with(1, account, Library::in_file());
        world.settle();
        for side in 0..3 {
            let own = format!("ITEM000{}", side + 1);
            world.set(side, EDITED, super::FIELDS[side], &format!("new {side}"));
            world.tag(side, EDITED, &format!("tag{side}"), true);
            world.file(side, &own, "COLL0000", false);
            world.file(side, &own, &format!("COLL000{side}"), true);
            world.create(side, &format!("NEWI000{side}"));
        }
        world.erase(0, "ITEM0004");
        world.set(1, "NOTE0000", "note", "<p>new</p>");
        world
    }
}

/// Usually every n-th statement; `ZN_SYNC_ALL=1` tries them all, as the nightly run does.
fn every(n: usize) -> impl Iterator<Item = usize> {
    (0..).step_by(if std::env::var_os("ZN_SYNC_ALL").is_some() { 1 } else { n })
}

/// A sync that meets each kind of fault at every single statement and request there is.
#[test]
fn a_fault_at_any_point_breaks_nothing() {
    let sql = [Sql::Fails, Sql::DiskFull, Sql::NoRoom, Sql::Stops, Sql::Edit].map(|what| -> Box<dyn Fn(usize) -> Fault> { Box::new(move |n| Fault::Sql(n, what)) });
    let wire = [Wire::NotSent, Wire::AnswerLost, Wire::AnswerCut, Wire::ServerError, Wire::EditElsewhere]
        .map(|what| -> Box<dyn Fn(usize) -> Fault> { Box::new(move |n| Fault::Wire(n, what)) });
    let kinds: Vec<_> = sql.into_iter().chain(wire).collect();
    // Usually a sample. `ZN_SYNC_PART=0/8` to `7/8` together try every point, as the nightly run does.
    let part = std::env::var("ZN_SYNC_PART").ok();
    let part = part.as_deref().and_then(|p| p.split_once('/')).map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()));
    for account in [Some(USER), None] {
        for route in [Route::ZoteroOrg, Route::ReadAndWriteZotero] {
            for kind in &kinds {
                let is_wire = matches!(kind(0), Fault::Wire(..));
                if is_wire && matches!(route, Route::ReadAndWriteZotero) {
                    continue;
                }
                let (first, step) = part.unwrap_or((0, if is_wire { 3 } else { 211 }));
                let tried = (first..).step_by(step).take_while(|n| one_fault(account, route, kind(*n))).count();
                println!("{account:?} {route:?} {:?}: {tried}", kind(0));
            }
        }
    }
    for account in [Some(USER), None] {
        for what in [Disk::NotWritten, Disk::StoppedAfter] {
            one_fault(account, Route::ReadAndWriteZotero, Fault::Disk(what));
        }
    }
}

/// The same for the first sync of a library, which also makes the tables for Zotero.
#[test]
fn a_fault_in_the_first_sync_breaks_nothing() {
    for account in [Some(USER), None] {
        for route in [Route::ZoteroOrg, Route::ReadZotero, Route::ReadAndWriteZotero] {
            for what in [Sql::Fails, Sql::DiskFull, Sql::NoRoom, Sql::Stops] {
                for n in every(211) {
                    let run = std::panic::AssertUnwindSafe(|| {
                        let mut world = World::with(1, account, Library::in_file());
                        // Without an account, Zotero is empty at first.
                        let title = if account.is_some() { "mine" } else { "t" };
                        world.set(1, "ITEM0001", "title", title);
                        let happened = world.faulty_sync(route, Fault::Sql(n, what));
                        let end = world.settle();
                        assert_eq!(end.len(), 9, "{end:?}");
                        assert_eq!(end["ITEM0001"]["title"], json!(title));
                        world.zinc.check();
                        happened
                    });
                    let run = std::panic::catch_unwind(run);
                    if !run.unwrap_or_else(|_| panic!("{account:?} {route:?} {n} {what:?}")) {
                        break;
                    }
                }
            }
        }
    }
}

/// `ZN_SYNC_CASE="Some(7) ZoteroOrg Sql(24, Fails)"` runs one case and prints what it does.
#[test]
fn one_case() {
    let Ok(wanted) = std::env::var("ZN_SYNC_CASE") else { return };
    let number = |name: &str| wanted.split_once(name)?.1.split(&[',', ')'][..]).next()?.parse::<usize>().ok();
    let named = |name: &str| wanted.contains(name);
    let fault = if let Some(n) = number("Sql(") {
        let all = [Sql::Fails, Sql::DiskFull, Sql::NoRoom, Sql::Stops, Sql::Edit];
        Fault::Sql(n, *all.iter().find(|w| named(&format!("{w:?}"))).unwrap())
    } else if let Some(n) = number("Wire(") {
        let all = [Wire::NotSent, Wire::AnswerLost, Wire::AnswerCut, Wire::ServerError, Wire::EditElsewhere];
        Fault::Wire(n, *all.iter().find(|w| named(&format!("{w:?}"))).unwrap())
    } else {
        Fault::Disk(if named("NotWritten") { Disk::NotWritten } else { Disk::StoppedAfter })
    };
    let all = [Route::ZoteroOrg, Route::ReadZotero, Route::ReadAndWriteZotero];
    let route = *all.iter().find(|r| named(&format!(" {r:?} "))).unwrap();
    one_fault(named("Some").then_some(USER), route, fault);
}

fn one_fault(account: Option<i64>, route: Route, fault: Fault) -> bool {
    let run = std::panic::AssertUnwindSafe(|| {
        let mut world = World::with_unsent_changes(account);
        world.zinc.log.set(std::env::var_os("ZN_SYNC_CASE").is_some());
        let happened = world.faulty_sync(route, fault);
        world.zinc.log.set(false);
        if happened && matches!(fault, Fault::Sql(_, Sql::Edit) | Fault::Wire(_, Wire::EditElsewhere)) {
            // Seen by the sync that was running, or by the next one, but never lost.
            let end = world.settle();
            assert!(end[EDITED]["tags"].as_array().unwrap().contains(&json!("meanwhile")), "the edit is lost: {end:?}");
            nothing_is_lost(&end);
        } else {
            nothing_is_lost(&world.settle());
        }
        world.zinc.check();
        happened
    });
    std::panic::catch_unwind(run).unwrap_or_else(|_| panic!("{account:?} {route:?} {fault:?}"))
}

/// Zinc sends an edit and stops, then someone else puts the old value back. Once Zinc has noted that
/// its edit arrived, that is a change of theirs. Before that nobody can tell it from an edit that
/// never arrived, and ours stays.
#[test]
fn a_change_put_back_elsewhere_is_not_overwritten() {
    for account in [Some(USER), None] {
        for n in every(7) {
            let mut world = World::with(1, account, Library::in_file());
            world.settle();
            world.set(0, EDITED, "title", "new");
            let happened = world.faulty_sync(Route::ZoteroOrg, Fault::Sql(n, Sql::Stops));
            let there = world.server.lock().unwrap().objects[EDITED].0;
            let known = world.zinc.query_rows(
                "SELECT version FROM websync_versions WHERE key = ?",
                &[SqlValue::Text(EDITED.to_owned())],
            );
            let sent = world.views()[2][EDITED]["title"] == json!("new");
            let noted = sent && known.unwrap()[0].get_i64("version") == Some(there);
            world.set(2, EDITED, "title", "t");
            let end = world.settle();
            let wanted = if noted { "t" } else { "new" };
            assert_eq!(end[EDITED]["title"], json!(wanted), "{account:?}, stopped at {n}");
            if !happened {
                break;
            }
        }
    }
}

/// A paper made here can arrive on zotero.org without Zinc knowing. Deleting it here must delete it
/// there as well.
#[test]
fn a_new_paper_deleted_after_a_stop_does_not_come_back() {
    for account in [Some(USER), None] {
        for route in [Route::ZoteroOrg, Route::ReadAndWriteZotero] {
            for n in every(7) {
                let mut world = World::with(1, account, Library::in_file());
                world.settle();
                world.create(0, "NEWI0009");
                let happened = world.faulty_sync(route, Fault::Sql(n, Sql::Stops));
                world.erase(0, "NEWI0009");
                assert!(!world.settle().contains_key("NEWI0009"), "{account:?} {route:?}, stopped at {n}");
                if !happened {
                    break;
                }
            }
        }
    }
}

/// zotero.org refuses an edit because someone else made the same one first. Undoing ours is then no
/// reason to undo theirs.
#[test]
fn a_refused_edit_does_not_claim_the_same_edit_of_someone_else() {
    for n in 0.. {
        let mut world = World::with(1, Some(USER), Library::in_file());
        world.settle();
        world.set(0, EDITED, "title", "new");
        world.trouble.0.wire.set(Some((n, Wire::SameEditElsewhere)));
        // Only the first try: the app would read again at once.
        drop(world.push_only());
        let happened = world.trouble.0.wire.take().is_none();
        world.set(0, EDITED, "title", "t");
        let wanted = if happened { "new" } else { "t" };
        assert_eq!(world.settle()[EDITED]["title"], json!(wanted), "at request {n}");
        if !happened {
            break;
        }
    }
}

/// Every change of [`World::with_unsent_changes`].
fn nothing_is_lost(end: &std::collections::BTreeMap<String, serde_json::Value>) {
    for side in 0..3 {
        assert_eq!(end[EDITED][super::FIELDS[side]], json!(format!("new {side}")), "side {side}");
        assert!(end[EDITED]["tags"].as_array().unwrap().contains(&json!(format!("tag{side}"))), "tag of side {side}");
        let filed = &end[&format!("ITEM000{}", side + 1)]["collections"];
        let wanted = json!([format!("COLL000{side}")]);
        assert_eq!(*filed, wanted, "collections of side {side}");
        assert!(end.contains_key(&format!("NEWI000{side}")), "new paper of side {side}");
    }
    assert!(!end.contains_key("ITEM0004"), "a deleted paper came back");
    assert_eq!(end["NOTE0000"]["note"], json!("<p>new</p>"));
}

/// The other half of the test below: edits and syncs until it is killed.
#[test]
fn victim() {
    let Ok(folder) = std::env::var("ZN_SYNC_VICTIM") else { return };
    let mut library = Library {
        db: RefCell::new(None),
        folder: Some(folder.into()),
        plan: Cell::new(None),
        stopped: Cell::new(false),
        log: Cell::new(false),
    };
    library.open();
    let mut world = World::with(u64::from(std::process::id()), None, library);
    println!("ready");
    for step in 0.. {
        for side in 0..3 {
            let key = format!("ITEM000{}", world.pick(5));
            world.set(side, &key, super::FIELDS[side], &format!("{side}-{step}"));
            world.tag(side, &key, &format!("tag{side}"), step % 2 == 0);
        }
        drop(world.try_zotero_org());
        drop(world.service.pull(&world.zinc));
        drop(world.service.push(&world.zinc));
    }
}

/// A whole program that is killed, instead of a statement that fails.
#[test]
fn a_killed_program_leaves_a_sound_library() {
    use std::io::{BufRead, BufReader};
    let kills = std::env::var("ZN_SYNC_KILLS").ok().and_then(|n| n.parse().ok()).unwrap_or(8);
    for kill in 0..kills {
        let library = Library::in_file();
        library.db.take();
        let mut victim = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["faults::victim", "--exact", "--nocapture"])
            .env("ZN_SYNC_VICTIM", library.folder.as_ref().unwrap())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(victim.stdout.take().unwrap()).lines();
        assert!(lines.any(|line| line.unwrap().ends_with("ready")), "it stopped by itself");
        std::thread::sleep(std::time::Duration::from_micros(20_000 + kill * 7_919 % 160_000));
        assert!(victim.try_wait().unwrap().is_none(), "it stopped by itself");
        victim.kill().unwrap();
        victim.wait().unwrap();
        library.db.replace(Some(RusqliteBackend::open_library(&library.path()).unwrap()));
        library.check();
    }
}

/// Long random histories in which most syncs meet a fault.
#[test]
fn no_edit_is_lost_when_syncs_fail() {
    each_history(6, |seed, account| {
        super::no_edit_is_lost(World::with(seed * 7919, account, Library::in_file()), seed, account);
    });
}

#[test]
fn all_three_agree_after_syncs_that_fail() {
    each_history(6, |seed, account| {
        super::all_three_agree(World::with(seed * 104_729, account, Library::in_file()), seed, account);
    });
}
