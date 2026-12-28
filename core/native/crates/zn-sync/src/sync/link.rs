//! Zinc, Zotero on this computer and zotero.org, all in step.
//!
//! Each side has its own queue of unsent changes. A change read from one side enters the queue for
//! the other, and one made in Zinc enters both.
//!
//! When Zotero syncs with the same zotero.org account as Zinc, a change must not travel both ways:
//! what Zinc wrote into Zotero would look like a new edit there, and could undo a later change made
//! on another computer. Then zotero.org is the only place where changes are exchanged
//! ([`shares_account`]): what Zotero has not sent yet is shown here at once, but Zotero sends it
//! ([`preview`]), nothing is written into Zotero, and objects are deleted when zotero.org says so.

use std::collections::HashSet;

use serde_json::{Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::keys::in_tx;
use zn_db::migrations::{QUIET_ZOTERO, install_zotero_queue};

use crate::websync::merge::{MergeKind, SETS, Side, bare_note, reconcile, same_version};
use crate::websync::pull::{Decision, EntityType, FOR_LOCAL_ZOTERO, FOR_ZOTERO_ORG, local_version, object};
use crate::websync::state::{SyncModeName, ZOTERO_LOCAL_SOURCE_KEY, get_state, set_state, sync_mode};

/// Whether this library keeps a queue for Zotero on this computer.
pub fn is_linked(db: &dyn SqlBackend) -> CoreResult<bool> {
    let found = db.query_rows("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'zotero_outbox'", &[])?;
    Ok(!found.is_empty())
}

/// Starts the queue for Zotero on this computer.
///
/// Older versions had one queue for both sides. It is taken over when only Zotero on this computer
/// used it since. Otherwise nobody knows what Zotero has, and everything is compared once. The dates are
/// those of the objects: nothing was changed just now.
pub(crate) fn link(db: &dyn SqlBackend) -> CoreResult<()> {
    if is_linked(db)? {
        return Ok(());
    }
    in_tx(db, || {
        let same_history = get_state(db, ZOTERO_LOCAL_SOURCE_KEY)?.is_some();
        install_zotero_queue(db)?;
        db.execute_batch(if same_history {
            "INSERT INTO zotero_base(type, key, date_modified) SELECT type, key, date_modified FROM sync_base;
             INSERT INTO zotero_outbox(seq, type, key, op, at, library_id)
                SELECT seq, type, key, op, at, library_id FROM sync_outbox;"
        } else {
            "DELETE FROM sync_state WHERE name = 'last_pull_at';
             INSERT INTO zotero_outbox(type, key, op) SELECT 'collection', key, 'upsert' FROM collections WHERE library_id = 1;
             INSERT INTO zotero_outbox(type, key, op, at) SELECT 'item', key, 'upsert', date_modified FROM items WHERE library_id = 1;
             INSERT INTO zotero_outbox(type, key, op, at) SELECT 'annotation', a.key, 'upsert', a.date_modified
                FROM annotations a JOIN items i ON i.key = a.attachment_key WHERE i.library_id = 1;"
        })
    })
}

/// How far this library has followed zotero.org; `None` when it does not sync with it.
pub(crate) fn followed_version(db: &dyn SqlBackend) -> CoreResult<Option<i64>> {
    if sync_mode(db)? != SyncModeName::ZoteroOrg {
        return Ok(None);
    }
    number(db, "web_library_version")
}

const ZOTERO_ACCOUNT: &str = "zotero_local_account";

fn number(db: &dyn SqlBackend, name: &str) -> CoreResult<Option<i64>> {
    Ok(get_state(db, name)?.and_then(|v| v.trim().parse().ok()))
}

/// Whether Zotero on this computer syncs with the same zotero.org account as this library.
pub fn shares_account(db: &dyn SqlBackend) -> CoreResult<bool> {
    let zotero = number(db, ZOTERO_ACCOUNT)?;
    Ok(zotero.is_some() && zotero == number(db, "web_bound_user_id")? && followed_version(db)?.is_some())
}

/// Whether the object is new in Zotero, which has not sent it to zotero.org yet. Edits made here
/// wait until it has: two programs must not create the same object there.
pub(crate) fn zotero_creates(db: &dyn SqlBackend, kind: &str, key: &str) -> CoreResult<bool> {
    let object = [SqlValue::Text(kind.to_owned()), SqlValue::Text(key.to_owned())];
    let found = db.query_rows(
        "SELECT 1 FROM zotero_base WHERE type = ?1 AND key = ?2
         AND NOT EXISTS (SELECT 1 FROM websync_versions WHERE type = ?1 AND key = ?2)",
        &object,
    )?;
    Ok(!found.is_empty())
}

/// Zotero no longer has the object, or will not have it after its next sync.
pub(crate) fn forget_in_zotero(db: &dyn SqlBackend, kind: &str, key: &str) -> CoreResult<()> {
    db.execute(
        "DELETE FROM zotero_base WHERE type = ? AND key = ?",
        &[SqlValue::Text(kind.to_owned()), SqlValue::Text(key.to_owned())],
    )?;
    Ok(())
}

/// The version of the object that zotero.org had when Zinc last received or sent it.
fn server_version(db: &dyn SqlBackend, kind: EntityType, key: &str) -> CoreResult<Option<i64>> {
    let rows = db.query_rows(
        "SELECT version FROM websync_versions WHERE type = ? AND key = ?",
        &[SqlValue::Text(kind.as_str().to_owned()), SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("version")))
}

/// The tags, collections and relations that zotero.org has of an object, while changes of Zotero that
/// it has not sent are shown here. Sending the ones here would send Zotero's changes too.
pub(crate) fn sets_on_server(db: &dyn SqlBackend, kind: EntityType, key: &str) -> CoreResult<Option<Map<String, Value>>> {
    let rows = db.query_rows("SELECT data FROM zotero_shown WHERE type = ? AND key = ?", &object(kind, key))?;
    Ok(match rows.first().and_then(|r| r.get_str("data")) {
        Some(data) => Some(serde_json::from_str(data)?),
        None => None,
    })
}

pub(crate) fn set_sets_on_server(
    db: &dyn SqlBackend,
    kind: EntityType,
    key: &str,
    version: Option<&Map<String, Value>>,
) -> CoreResult<()> {
    let [kind, key] = object(kind, key);
    let Some(version) = version else {
        db.execute("DELETE FROM zotero_shown WHERE type = ? AND key = ?", &[kind, key])?;
        return Ok(());
    };
    let sets: Map<String, Value> =
        SETS.iter().filter_map(|f| Some(((*f).to_owned(), version.get(*f)?.clone()))).collect();
    db.execute(
        "INSERT OR REPLACE INTO zotero_shown(type, key, data) VALUES(?, ?, ?)",
        &[kind, key, SqlValue::Text(serde_json::to_string(&sets)?)],
    )?;
    Ok(())
}

/// What to do with Zotero's version `theirs` of an object when both sync with the same account.
/// `None`: Zotero got it from zotero.org, as Zinc does, and there is nothing to do.
///
/// A change that Zotero has not sent yet is shown here at once. It is no change of ours, so it does
/// not enter the queue for zotero.org: Zotero sends it.
///
/// `cached` is what Zotero last got from or sent to zotero.org.
pub(crate) fn preview(
    db: &dyn SqlBackend,
    kind: EntityType,
    key: &str,
    theirs: &Map<String, Value>,
    cached: Option<&Map<String, Value>>,
) -> CoreResult<Option<Decision>> {
    let number = |field: &str| theirs.get(field).and_then(Value::as_i64).unwrap_or(0);
    let (version, synced) = (number("version"), number("synced") == 1);
    let Some(ours) = local_version(db, kind, key)? else {
        if synced || version > 0 {
            // Deleted on zotero.org, or not received from there yet.
            return Ok(None);
        }
        set_quiet(db, "suppress", true)?;
        FOR_ZOTERO_ORG.set_pristine(db, kind, key, theirs)?;
        return Ok(Some(Decision::Apply));
    };
    let unsent = FOR_ZOTERO_ORG.has(db, kind, key)?;
    let shown = sets_on_server(db, kind, key)?;
    let in_step = server_version(db, kind, key)? == Some(version);
    // When Zinc is ahead, a change that Zotero gave up is still shown here until Zotero catches up.
    if synced && in_step {
        set_sets_on_server(db, kind, key, None)?;
    }
    if same_version(&ours, theirs) {
        FOR_LOCAL_ZOTERO.clear(db, kind, key)?;
        return Ok(None);
    }
    if synced && !unsent && in_step {
        // Zotero gave up a change that was shown here.
        set_quiet(db, "suppress", true)?;
        FOR_LOCAL_ZOTERO.clear(db, kind, key)?;
        return Ok(Some(Decision::Apply));
    }
    let before = FOR_LOCAL_ZOTERO.pristine(db, kind, key)?;
    let merge_kind = match kind {
        EntityType::Collection => MergeKind::Collection,
        EntityType::Item | EntityType::Annotation => MergeKind::Item,
    };
    if synced {
        // One of the two is ahead. What Zotero has is the base for its next change.
        FOR_LOCAL_ZOTERO.remember(db, kind, key, theirs)?;
        if !in_step {
            return Ok(None);
        }
        // This is what zotero.org has. What else is in the version that our changes are compared with
        // are changes of Zotero that were shown here.
        let Some(before) = FOR_ZOTERO_ORG.pristine(db, kind, key)?.filter(|p| !same_version(p, theirs)) else {
            return Ok(None);
        };
        let merged = reconcile(merge_kind, Some(&before), &ours, theirs, Side::Local).merged;
        // Zotero gave them up, and there are changes of our own as well.
        FOR_ZOTERO_ORG.rewrite(db, kind, key, |sent| reconcile(merge_kind, Some(&before), sent, theirs, Side::Remote).merged)?;
        if same_version(&merged, theirs) {
            FOR_LOCAL_ZOTERO.clear(db, kind, key)?;
        }
        if same_version(&merged, &ours) {
            return Ok(None);
        }
        set_quiet(db, "suppress", true)?;
        return Ok(Some(Decision::ApplyMerged(merged)));
    }
    let sent = FOR_ZOTERO_ORG.pristine(db, kind, key)?;
    let seen = before.unwrap_or_else(|| ours.clone());
    let base = match cached {
        // Both have the same version from zotero.org. What differs, apart from our own unsent changes, is
        // what Zotero changed or took back.
        _ if in_step && !unsent => ours.clone(),
        _ if in_step && sent.is_some() => sent.clone().unwrap_or_default(),
        // Zotero has synced since Zinc last looked. What it got from zotero.org is no change of Zotero.
        Some(cached) if seen.get("version").and_then(Value::as_i64) != Some(version) => {
            let mut base = complete(cached, Some(&ours));
            match theirs.get("path") {
                Some(path) => base.insert("path".to_owned(), path.clone()),
                None => base.remove("path"),
            };
            base
        }
        _ => seen,
    };
    // Whether the same field was changed here too shows when both changes are on zotero.org.
    let prefer = if unsent { Side::Local } else { Side::Remote };
    let mut merged = reconcile(merge_kind, Some(&base), &ours, theirs, prefer).merged;
    if let Some(sent) = sent.as_ref().filter(|_| unsent) {
        // Zotero may have seen only the first of two changes, such as taking a paper out of a
        // collection and putting it back. What waits to be sent stays.
        merged = reconcile(merge_kind, Some(sent), &ours, &merged, Side::Local).merged;
    }
    if same_version(&merged, theirs) {
        FOR_LOCAL_ZOTERO.clear(db, kind, key)?;
    } else {
        FOR_LOCAL_ZOTERO.remember(db, kind, key, theirs)?;
    }
    if server_version(db, kind, key)?.is_some() {
        let sets = shown.unwrap_or_else(|| sent.as_ref().unwrap_or(&ours).clone());
        set_sets_on_server(db, kind, key, Some(&sets))?;
    }
    if server_version(db, kind, key)?.is_none() {
        FOR_ZOTERO_ORG.set_pristine(db, kind, key, theirs)?;
    } else if sent.is_some() {
        // Zotero's change is not among those that are compared with this version and sent.
        FOR_ZOTERO_ORG.rewrite(db, kind, key, |sent| reconcile(merge_kind, Some(&ours), sent, &merged, Side::Remote).merged)?;
    }
    if same_version(&merged, &ours) {
        return Ok(None);
    }
    set_quiet(db, "suppress", true)?;
    Ok(Some(Decision::ApplyMerged(merged)))
}

/// Drops what waits for Zotero without being news: changes that were undone or came back, and, when
/// Zotero hears of them from zotero.org, deletions.
pub(crate) fn drop_old_news(db: &dyn SqlBackend) -> CoreResult<()> {
    let shared = shares_account(db)?;
    let waiting = db.query_rows("SELECT DISTINCT type, key FROM zotero_outbox", &[])?;
    if waiting.is_empty() {
        return Ok(());
    }
    let collections = db.query_rows("SELECT key FROM collections WHERE library_id = 1", &[])?;
    let collections: HashSet<&str> = collections.iter().filter_map(|r| r.get_str("key")).collect();
    for row in &waiting {
        let (Some(kind), Some(key)) = (row.get_str("type").and_then(EntityType::from_str_opt), row.get_str("key")) else {
            continue;
        };
        let old = match local_version(db, kind, key)? {
            Some(ours) => match FOR_LOCAL_ZOTERO.pristine(db, kind, key)? {
                Some(mut theirs) => {
                    // Whoever deletes a collection takes its papers out of it.
                    if let Some(Value::Array(list)) = theirs.get_mut("collections") {
                        list.retain(|c| c.as_str().is_some_and(|c| collections.contains(c)));
                    }
                    same_version(&theirs, &ours)
                        && (shared
                            || (FOR_LOCAL_ZOTERO.sent(db, kind, key)?.is_empty()
                                && !(kind == EntityType::Item && has_file(db, key)?)))
                }
                // As zotero.org has it, so Zotero gets it or has it already.
                None => shared && !FOR_ZOTERO_ORG.has(db, kind, key)?,
            },
            None => shared,
        };
        if old {
            FOR_LOCAL_ZOTERO.clear(db, kind, key)?;
        }
    }
    Ok(())
}

/// An attachment can have a new file or place without a change in its fields.
fn has_file(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    let found = db.query_rows(
        "SELECT 1 FROM attachments WHERE item_key = ? AND path <> ''",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(!found.is_empty())
}

/// Remembers which account Zotero uses, and refuses to bring two accounts together.
pub(crate) fn check_account(db: &dyn SqlBackend, zotero: Option<i64>) -> CoreResult<()> {
    if number(db, ZOTERO_ACCOUNT)? != zotero {
        set_state(db, ZOTERO_ACCOUNT, zotero.map(|id| id.to_string()).as_deref())?;
    }
    let here = number(db, "web_bound_user_id")?;
    match (zotero, here) {
        (Some(zotero), Some(here)) if zotero != here && followed_version(db)?.is_some() => {
            Err(CoreError::InvalidInput(
                "Zotero on this computer and Zinc use different zotero.org accounts, so nothing was synced between them. Use the same account in both, or turn one of the two syncs off."
                    .to_owned(),
            ))
        }
        _ => Ok(()),
    }
}

/// Runs `f` with its changes kept out of the queue for Zotero, where they come from. Use it inside
/// a transaction.
pub(crate) fn from_zotero<T>(db: &dyn SqlBackend, f: impl FnOnce() -> CoreResult<T>) -> CoreResult<T> {
    let origin = db.query_rows("SELECT value FROM change_ctx WHERE name = 'origin'", &[])?;
    let origin = origin.first().and_then(|r| r.get_str("value"));
    set_quiet(db, QUIET_ZOTERO, true)?;
    db.execute("INSERT OR REPLACE INTO change_ctx(name, value) VALUES('origin', 'sync')", &[])?;
    let result = f()?;
    set_quiet(db, QUIET_ZOTERO, false)?;
    match origin {
        Some(origin) => db.execute(
            "UPDATE change_ctx SET value = ? WHERE name = 'origin'",
            &[SqlValue::Text(origin.to_owned())],
        )?,
        None => db.execute("DELETE FROM change_ctx WHERE name = 'origin'", &[])?,
    };
    Ok(result)
}

/// Keeps changes out of the queue that `flag` stands for.
pub(crate) fn set_quiet(db: &dyn SqlBackend, flag: &str, on: bool) -> CoreResult<()> {
    let sql = if on {
        "INSERT OR IGNORE INTO sync_flags(name) VALUES(?)"
    } else {
        "DELETE FROM sync_flags WHERE name = ?"
    };
    db.execute(sql, &[SqlValue::Text(flag.to_owned())])?;
    Ok(())
}

/// Zotero's version `theirs` of an item, with what its database does not have (or not in the form
/// zotero.org uses) taken from the version here.
pub(crate) fn complete(theirs: &Map<String, Value>, ours: Option<&Map<String, Value>>) -> Map<String, Value> {
    let mut out = theirs.clone();
    for field in ["md5", "mtime", "lastRead"] {
        out.remove(field);
        if let Some(value) = ours.and_then(|o| o.get(field)) {
            out.insert(field.to_owned(), value.clone());
        }
    }
    if let Some(note) = theirs.get("note").and_then(Value::as_str) {
        out.insert("note".to_owned(), Value::String(bare_note(note).to_owned()));
    }
    out
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn linked_library(path: &str) -> zn_db::db::rusqlite_backend::RusqliteBackend {
    let db = zn_db::db::rusqlite_backend::RusqliteBackend::open_library(path).unwrap();
    link(&db).unwrap();
    db
}
