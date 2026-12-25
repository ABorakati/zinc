//! Replacing a file somebody else may be writing at the same moment, without losing their text.
//!
//! Comparing a file with what was read and then renaming a new one over it leaves a gap: a save
//! that lands in between, or later through a handle that was already open, goes into a file that
//! has no name any more. So [`NoteWriter::replace`] trades places instead: the old file keeps a name
//! in a folder of Zinc's and is followed there. Text that turns up in it is somebody's save. It goes
//! back into the note, unless the note has a newer save by then; that text is put with the
//! originals, and the user is told. The old file is deleted once it has been there for
//! [`KEEP_DISPLACED_MS`] and no program has it open.
//!
//! Nothing is replaced while another program has it open for writing.
//!
//! A copy of a note is deleted only after the note was read back under its own name and holds what
//! Zinc wrote, or a text made from that ([`NoteWriter::check_note`]). Else the text from before is
//! kept as "unsaved", and the user is told.
//!
//! The text from before every change is also saved ([`Store`]): in Zinc's data folder or, so that a
//! note never leaves the drive it is on, in a `.zinc` folder at the root of the watched folder.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Error, ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use zn_base::util::format_iso_utc;

use crate::doc_watch_service::{atomic_write_bytes, fnv1a_hash, metadata_stamp};

/// How long the replaced file is kept at least, to catch a program that still writes into it.
pub const KEEP_DISPLACED_MS: u64 = 10_000;

/// How long, and up to how much in total, the originals of changed notes are kept.
const KEEP_ORIGINALS: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_ORIGINALS_BYTES: u64 = 200 * 1024 * 1024;
/// Old originals are looked for again after this much was added, and once a day.
const PRUNE_EVERY_BYTES: u64 = 8 * 1024 * 1024;

/// The folder for notes that are on another drive than Zinc's data folder.
const LOCAL_STORE: &str = ".zinc";

/// Lists the [`LOCAL_STORE`] folders with copies in them, so that those are also cleaned up when
/// their folder is not watched any more. In Zinc's data folder.
const LOCAL_STORES_LIST: &str = ".zinc-folders";

/// Replaced files are called `.zinc-old-<hash>-<hash>-<process>-<number>`, after what Zinc read and
/// what it wrote, so one left behind by a crash can still be checked. A new text has that name too
/// until it trades places with the note. See [`twin`] and [`note_name_file`] for its companions.
const DISPLACED_PREFIX: &str = ".zinc-old-";
/// New texts that are still being written.
const UNFINISHED_PREFIX: &str = ".zinc-new-";
/// Ends the name of a copy that holds text the note does not have. It is never deleted.
const UNSAVED_MARK: &str = " unsaved";

/// An unfinished copy older than this was left by a crash.
const OLD_TEMP: Duration = Duration::from_secs(24 * 60 * 60);

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// One file to replace.
pub struct Change<'a> {
    /// The watched folder or document it belongs to.
    pub owner: &'a Path,
    pub note: &'a Path,
    /// What the caller read.
    pub expected: &'a [u8],
    pub new: &'a [u8],
    pub now_ms: u64,
}

pub enum Replaced {
    /// The file is new, and has this `(mtime_nanos, byte_len)`.
    Done((u128, u64)),
    /// Somebody else changed the file since it was read. It holds their text.
    Changed,
    /// Another program has the file open for writing. The file is as it was.
    InUse,
    /// Watching stopped meanwhile. The file is as it was.
    NotAllowed,
}

/// A file that was in the place of a note and is followed until nobody can write into it any more.
struct Displaced {
    owner: PathBuf,
    /// `None` when an earlier run could not say.
    note: Option<PathBuf>,
    file: PathBuf,
    /// Hashes of the texts that need no care: what Zinc read, what it wrote and what is with the
    /// originals.
    known: Vec<u64>,
    /// `None` once the note was read back.
    unchecked: Option<Unchecked>,
    since_ms: u64,
}

/// What it takes to tell, after a change, whether the note still has its text.
#[derive(Clone)]
struct Unchecked {
    /// The copy of the note from before.
    original: PathBuf,
    /// The file Zinc put under the note's name.
    placed: Option<FileId>,
    edits: Vec<TokenCount>,
}

/// A piece of text, by its hash, that is not as often in the new text of a note as in the old one.
#[derive(Clone, Copy)]
struct TokenCount {
    token: u64,
    old: u32,
    new: u32,
}

impl Displaced {
    fn knows(&self, text: &[u8]) -> bool {
        self.known.contains(&fnv1a_hash(text))
    }

    fn is_ripe(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.since_ms) >= KEEP_DISPLACED_MS
    }

    /// Remember, also for the next run, that the text from before the change needs no more care.
    fn set_checked(&mut self) {
        if self.unchecked.take().is_some()
            && let Some(note) = &self.note
            && let Err(err) =
                atomic_write_bytes(&note_name_file(&self.file), &note_name_text(note, None))
        {
            log::debug!("cite watch: {}: {err}", self.file.display());
        }
    }

    /// Whether the note, read under its own name, has the text Zinc wrote or one made from it.
    fn has_its_text(&self) -> io::Result<bool> {
        let (Some(note), Some(unchecked)) = (&self.note, &self.unchecked) else {
            return Ok(false);
        };
        let (now, id) = read_with_id(note)?;
        if self.known[..2].contains(&fnv1a_hash(&now)) {
            return Ok(true);
        }
        let old = fs::read(&unchecked.original)
            .or_else(|_| fs::read(&self.file))
            .map_err(|err| Error::other(format!("the original is gone: {err}")))?;
        let (Ok(now), Ok(old)) = (str::from_utf8(&now), str::from_utf8(&old)) else {
            return Ok(false);
        };
        let now = tokens(now);
        if contains_in_order(&now, tokens(old)) {
            return Ok(true);
        }
        // Everything Zinc added is there, so this was made after Zinc's change.
        let mut added = unchecked.edits.iter().filter(|edit| edit.new > edit.old).peekable();
        let counts = token_counts(&now);
        let has_edits = added.peek().is_some()
            && added.all(|edit| counts.get(&edit.token).is_some_and(|&count| count >= edit.new));
        if !has_edits || unchecked.placed == Some(id) {
            return Ok(has_edits);
        }
        // But it is another file, maybe from another computer: is all the user's text in there?
        let is_kept = |token: &u64| {
            !unchecked.edits.iter().any(|edit| edit.token == *token && edit.new < edit.old)
        };
        Ok(contains_in_order(&now, tokens(old).into_iter().filter(is_kept)))
    }
}

/// Something the user has to know, for as long as `file` is there.
struct Report {
    message: String,
    file: PathBuf,
}

/// A folder with copies of notes from before Zinc changed them, and replaced files.
struct Store {
    dir: PathBuf,
    /// Bytes added since old copies were last removed.
    unpruned: u64,
    /// Bytes in copies that are never removed.
    unsaved: u64,
}

type Swap = Box<dyn Fn(&Path, &Path) -> io::Result<PathBuf> + Send>;

pub struct NoteWriter {
    /// Zinc's data folder, then the [`LOCAL_STORE`] folders in use.
    stores: Vec<Store>,
    displaced: Vec<Displaced>,
    reports: Vec<Report>,
    /// How many of the reports [`NoteWriter::settle`] has returned.
    returned: usize,
    /// The day old copies were last removed.
    tidied: Option<u64>,
    /// [`swap_files`], replaced by tests that write at the worst moment.
    pub swap: Swap,
    /// [`is_as_private`], replaced by tests that have one drive.
    as_private: fn(&File, &Metadata, &Path) -> io::Result<bool>,
}

impl NoteWriter {
    pub fn new(originals: PathBuf) -> Self {
        let mut writer = Self {
            stores: Vec::new(),
            displaced: Vec::new(),
            reports: Vec::new(),
            returned: 0,
            tidied: None,
            swap: Box::new(swap_files),
            as_private: is_as_private,
        };
        writer.store_at(originals);
        writer
    }

    fn store_at(&mut self, dir: PathBuf) -> usize {
        let known = self.stores.iter().position(|store| store.dir == dir);
        known.unwrap_or_else(|| {
            self.stores.push(Store {
                dir,
                unpruned: PRUNE_EVERY_BYTES,
                unsaved: 0,
            });
            self.stores.len() - 1
        })
    }

    /// Make `change`, keeping the note's permissions, owner, tags and other attributes. `permit` is
    /// asked last and held while the note changes.
    pub fn replace<P>(
        &mut self,
        change: &Change<'_>,
        permit: impl Fn() -> Option<P>,
    ) -> io::Result<Replaced> {
        // Swapping a symbolic link would leave its target stale.
        let note = fs::canonicalize(change.note)?;
        // Asked before Zinc has it open itself.
        if is_open_in_another_program(&note) {
            return Ok(Replaced::InUse);
        }
        let at = {
            let source = File::open(&note)?;
            let meta = source.metadata()?;
            if meta.permissions().readonly() {
                return Err(Error::new(ErrorKind::PermissionDenied, "the file is read-only"));
            }
            if link_count(&source, &meta)? > 1 {
                return Err(Error::other(
                    "the file has more than one name (hard links), and only one of them would change",
                ));
            }
            if fs::read(&note)? != change.expected {
                return Ok(Replaced::Changed);
            }
            let data = &self.stores[0].dir;
            make_private_dir(data)
                .map_err(|err| Error::other(format!("the original cannot be kept: {err}")))?;
            if (self.as_private)(&source, &meta, data)? {
                0
            } else {
                self.local_store(change.owner, &note)?
            }
        };
        self.check_earlier_changes(&note);
        let replaced = match self.replace_in(at, change, &note, &permit) {
            // One drive, but its parts are kept apart.
            Err(err) if at == 0 && err.kind() == ErrorKind::CrossesDevices => {
                let at = self.local_store(change.owner, &note)?;
                self.replace_in(at, change, &note, &permit)
            }
            replaced => replaced,
        };
        match replaced {
            Err(err) if err.kind() == ErrorKind::ResourceBusy => Ok(Replaced::InUse),
            // Another program made a file of that name while the note was on its way.
            Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(Replaced::Changed),
            replaced => replaced,
        }
    }

    /// The store on the drive of `note`: at the root of the watched folder, or beside a document.
    fn local_store(&mut self, owner: &Path, note: &Path) -> io::Result<usize> {
        let dir = local_store_dir(owner)?;
        make_private_dir(&dir).map_err(|err| {
            Error::new(
                err.kind(),
                format!("Zinc keeps the original in {}, which cannot be made: {err}", dir.display()),
            )
        })?;
        let source = File::open(note)?;
        if !(self.as_private)(&source, &source.metadata()?, &dir)? {
            return Err(Error::other(format!(
                "the note is on another drive than {}, where Zinc would keep the original",
                dir.display()
            )));
        }
        let is_new = self.stores.iter().all(|store| store.dir != dir);
        let at = self.store_at(dir);
        if is_new {
            self.remember_stores();
        }
        Ok(at)
    }

    /// Write down which other folders than Zinc's own have copies in them.
    fn remember_stores(&self) {
        let own = &self.stores[0].dir;
        let list = own.join(LOCAL_STORES_LIST);
        let dirs: Vec<&str> = self.stores[1..].iter().filter_map(|store| store.dir.to_str()).collect();
        let text = dirs.join("\n");
        if text == fs::read_to_string(&list).unwrap_or_default() {
            return;
        }
        let written = if text.is_empty() {
            fs::remove_file(&list)
        } else {
            make_private_dir(own).and_then(|()| atomic_write_bytes(&list, text.as_bytes()).map(drop))
        };
        if let Err(err) = written {
            log::warn!("cite watch: cannot write {}: {err}", list.display());
        }
    }

    /// [`NoteWriter::replace`], keeping the old file in store `at`. Fails with
    /// [`ErrorKind::CrossesDevices`], having changed nothing, when that is on another drive.
    fn replace_in<P>(
        &mut self,
        at: usize,
        change: &Change<'_>,
        note: &Path,
        permit: &impl Fn() -> Option<P>,
    ) -> io::Result<Replaced> {
        let original = self.save_original(at, note, change.expected)?;
        let known = vec![fnv1a_hash(change.expected), fnv1a_hash(change.new)];
        let temp = self.stores[at].dir.join(format!(
            "{DISPLACED_PREFIX}{:016x}-{:016x}-{}-{}",
            known[0],
            known[1],
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let replaced = prepare(&temp, change, note, &original).and_then(|(stamp, unchecked)| {
            let displaced = Displaced {
                owner: change.owner.to_path_buf(),
                note: Some(note.to_path_buf()),
                file: temp.clone(),
                known,
                unchecked: Some(unchecked),
                since_ms: change.now_ms,
            };
            self.swap_in(change, note, displaced, stamp, permit)
        });
        if !matches!(replaced, Ok(Replaced::Done(_)))
            && fs::read(note).is_ok_and(|text| text == change.expected)
        {
            remove(&original);
        }
        replaced
    }

    /// Swap `displaced.file`, which holds the new text, with `note`.
    fn swap_in<P>(
        &mut self,
        change: &Change<'_>,
        note: &Path,
        mut displaced: Displaced,
        stamp: (u128, u64),
        permit: &impl Fn() -> Option<P>,
    ) -> io::Result<Replaced> {
        let temp = displaced.file.clone();
        let Some(_permit) = permit() else {
            discard(&temp);
            return Ok(Replaced::NotAllowed);
        };
        if !fs::read(note).is_ok_and(|text| text == change.expected) {
            discard(&temp);
            return Ok(Replaced::Changed);
        }
        if let Err(err) = self.trade_places(&mut displaced, change.now_ms) {
            if note.exists() {
                discard(&temp);
            }
            return Err(err);
        }
        if fs::read(&displaced.file).is_ok_and(|text| text == change.expected) {
            self.displaced.push(displaced);
            return Ok(Replaced::Done(stamp));
        }
        self.place(displaced, true, change.now_ms);
        Ok(Replaced::Changed)
    }

    /// Put `displaced.file` in the place of its note. It is the file that was there afterwards.
    fn trade_places(&mut self, displaced: &mut Displaced, now_ms: u64) -> io::Result<()> {
        let Some(note) = displaced.note.clone() else {
            return Err(ErrorKind::NotFound.into());
        };
        let swapped = (self.swap)(&note, &displaced.file);
        let failed = match swapped {
            Ok(file) => {
                displaced.file = file;
                displaced.since_ms = now_ms;
                return Ok(());
            }
            Err(err) => err,
        };
        // Where a swap takes two steps, it can fail between them.
        let old = twin(&displaced.file);
        if old.exists() {
            if !note.exists() {
                self.give_back(&note, &old);
            }
            if note.exists() && old.exists() {
                // Somebody made a new file there in between. Zinc has not read it, so it stays.
                self.displaced.push(Displaced {
                    owner: displaced.owner.clone(),
                    note: Some(note),
                    file: old,
                    known: displaced.known.clone(),
                    unchecked: displaced.unchecked.clone(),
                    since_ms: now_ms,
                });
            }
        }
        Err(failed)
    }

    /// Give a note its name back that a swap took and did not get to replace.
    fn give_back(&mut self, note: &Path, old: &Path) {
        let name = file_name(note);
        match move_new(old, note) {
            Ok(()) => self.report(
                format!("{name}: Zinc was stopped while it updated this note, and put it back as it was"),
                note.to_path_buf(),
            ),
            // The caller follows both files.
            Err(_) if note.exists() => {}
            Err(err) => self.report(
                format!(
                    "{name}: Zinc was stopped while it updated this note and cannot put it back \
                     ({err}). It is in {}",
                    old.display()
                ),
                old.to_path_buf(),
            ),
        }
    }

    /// Find the right place for `displaced`, which may hold somebody's text: the note when that text
    /// is newer than what is there and `may_change` says so, else the originals.
    fn place(&mut self, mut displaced: Displaced, may_change: bool, now_ms: u64) {
        // A file that was just swapped out had the note's name last, so on a tie it is the newer one.
        let mut had_the_name = false;
        // Each turn more needs another save within microseconds.
        for _ in 0..4 {
            let Ok(text) = fs::read(&displaced.file) else { break };
            if displaced.knows(&text) {
                break;
            }
            // The text from before was replaced by this one, which is what must not get lost now.
            displaced.set_checked();
            let note = displaced.note.as_deref().filter(|_| may_change);
            let in_note = note.and_then(|note| fs::read(note).ok());
            let is_newer = match (note, &in_note) {
                (Some(_), Some(there)) if displaced.knows(there) => true,
                (Some(note), Some(_)) => {
                    let saved = |path: &Path| fs::metadata(path).map_or(0, |m| metadata_stamp(&m).0);
                    let (here, there) = (saved(&displaced.file), saved(note));
                    here > there || (had_the_name && here == there)
                }
                _ => false,
            };
            if !is_newer || self.trade_places(&mut displaced, now_ms).is_err() {
                self.set_aside(displaced, &text, now_ms);
                return;
            }
            had_the_name = true;
            // What the note held before is the older text, unless it was saved again since.
            if let Ok(text) = fs::read(&displaced.file)
                && !displaced.knows(&text)
                && in_note.is_some_and(|there| there == text)
            {
                self.set_aside(displaced, &text, now_ms);
                return;
            }
        }
        displaced.since_ms = now_ms;
        self.displaced.push(displaced);
    }

    /// Put `text`, which `displaced` holds and the note does not, with the originals.
    fn set_aside(&mut self, mut displaced: Displaced, text: &[u8], now_ms: u64) {
        let is_final = displaced.is_ripe(now_ms) && !is_open_elsewhere(&displaced.file);
        let note = displaced.note.as_deref().unwrap_or(Path::new("Unknown note"));
        let said = format!("{}: another program saved while Zinc updated it.", file_name(note));
        let dir = displaced.file.parent().unwrap_or(Path::new(""));
        match write_copy(dir, note, text, UNSAVED_MARK) {
            Ok(kept) => {
                if let Some(store) = self.stores.iter_mut().find(|store| store.dir == dir) {
                    store.unsaved += text.len() as u64;
                }
                self.report(format!("{said} That text is in {}", kept.display()), kept);
                if is_final && fs::read(&displaced.file).is_ok_and(|now| now == text) {
                    discard(&displaced.file);
                    return;
                }
                displaced.known.push(fnv1a_hash(text));
            }
            Err(err) => self.report(
                format!("{said} That text is in {} ({err})", displaced.file.display()),
                displaced.file.clone(),
            ),
        }
        displaced.since_ms = now_ms;
        self.displaced.push(displaced);
    }

    /// Before a note is changed once more: what became of the changes before that?
    fn check_earlier_changes(&mut self, note: &Path) {
        let mut displaced = std::mem::take(&mut self.displaced);
        for earlier in displaced.iter_mut().filter(|d| d.note.as_deref() == Some(note)) {
            self.check_note(earlier);
        }
        displaced.append(&mut self.displaced);
        self.displaced = displaced;
    }

    /// Read the note of `displaced` back. When it does not have its text any more, the text from
    /// before the change is kept for good and the user is told. `false` when this has to be tried
    /// again; until then nothing of the note may be deleted.
    fn check_note(&mut self, displaced: &mut Displaced) -> bool {
        if displaced.unchecked.is_none() && displaced.note.is_some() {
            return true;
        }
        let what = match displaced.has_its_text() {
            Ok(true) => {
                displaced.set_checked();
                return true;
            }
            Ok(false) if displaced.note.is_none() => {
                "Zinc was stopped while it updated a note, and cannot tell which one"
            }
            Ok(false) => "another program put a different text there while Zinc updated it",
            Err(err) if err.kind() == ErrorKind::NotFound => {
                "it was gone right after Zinc updated it"
            }
            Err(_) => return false,
        };
        let note = displaced.note.as_deref().unwrap_or(Path::new("Unknown note"));
        let name = file_name(note).into_owned();
        let original = displaced.unchecked.as_ref().map(|unchecked| unchecked.original.as_path());
        let kept = match original.filter(|original| original.exists()) {
            Some(original) => {
                let kept = with_unsaved_mark(original);
                fs::rename(original, &kept).map(|()| kept)
            }
            // An earlier run was stopped right after it did that.
            None if original.is_some_and(|original| with_unsaved_mark(original).exists()) => {
                displaced.set_checked();
                return true;
            }
            None => fs::read(&displaced.file).and_then(|text| {
                let dir = displaced.file.parent().unwrap_or(Path::new(""));
                write_copy(dir, note, &text, UNSAVED_MARK)
            }),
        };
        match kept {
            Ok(kept) => {
                let store = self.stores.iter_mut().find(|store| kept.starts_with(&store.dir));
                if let (Some(store), Ok(meta)) = (store, fs::metadata(&kept)) {
                    store.unsaved += meta.len();
                }
                self.report(
                    format!("{name}: {what}. The text from before is in {}", kept.display()),
                    kept,
                );
                displaced.set_checked();
                true
            }
            Err(err) => {
                self.report(
                    format!("{name}: {what}. The text from before is in {} ({err})", displaced.file.display()),
                    displaced.file.clone(),
                );
                false
            }
        }
    }

    fn report(&mut self, message: String, file: PathBuf) {
        if self.reports.iter().all(|report| report.message != message) {
            log::warn!("cite watch: {message}");
            self.reports.push(Report { message, file });
        }
    }

    /// What the user has to know: where text is that is in no note.
    pub fn notices(&self) -> Vec<String> {
        let reports = self.reports.iter().filter(|report| report.file.exists());
        reports.map(|report| report.message.clone()).collect()
    }

    /// Why nothing is updated for now.
    pub fn why_stopped(&self) -> Option<String> {
        self.stores.iter().find(|store| store.is_full()).map(Store::why_full)
    }

    /// Whether there is no room for more originals, so no note may be changed.
    pub fn is_full(&mut self) -> bool {
        for store in self.stores.iter_mut().filter(|store| store.is_full()) {
            // The user may have made room.
            store.unsaved = unsaved_bytes(&store.dir);
        }
        self.stores.iter().any(Store::is_full)
    }

    /// Remove old originals when that was not done on `day` yet.
    pub fn tidy(&mut self, day: u64) {
        if self.tidied.replace(day) == Some(day) {
            return;
        }
        for store in &mut self.stores {
            store.prune();
        }
        // A folder that has nothing in it any more is forgotten, and one on a drive that is not
        // there now is not. A folder that is still watched comes back with its next change.
        let own = self.stores.remove(0);
        self.stores.retain(|store| {
            let has_files = fs::read_dir(&store.dir).is_ok_and(|mut files| files.next().is_some());
            let is_away = !store.dir.is_dir() && !store.dir.parent().is_some_and(Path::is_dir);
            if !has_files && !is_away {
                let _ = fs::remove_dir(&store.dir);
            }
            has_files || is_away
        });
        self.stores.insert(0, own);
        self.remember_stores();
    }

    fn save_original(&mut self, at: usize, note: &Path, text: &[u8]) -> io::Result<PathBuf> {
        let store = &mut self.stores[at];
        store.unpruned += text.len() as u64;
        if store.unpruned >= PRUNE_EVERY_BYTES {
            store.prune();
        }
        if store.is_full() {
            return Err(Error::new(ErrorKind::StorageFull, store.why_full()));
        }
        write_copy(&store.dir, note, text, "")
            .map_err(|err| Error::other(format!("the original cannot be kept: {err}")))
    }

    /// Take care of what earlier runs left in Zinc's own folder and in the folders they wrote down.
    pub fn adopt_own(&mut self, now_ms: u64) {
        let own = self.stores[0].dir.clone();
        let list = fs::read_to_string(own.join(LOCAL_STORES_LIST)).unwrap_or_default();
        self.adopt_store(own, now_ms);
        for dir in list.lines().map(PathBuf::from).filter(|dir| dir.ends_with(LOCAL_STORE)) {
            if self.stores.iter().all(|store| store.dir != dir) {
                self.store_at(dir.clone());
                self.adopt_store(dir, now_ms);
            }
        }
    }

    /// The same for a folder or document that is watched from now on, if it has a store of its own.
    pub fn adopt_local(&mut self, owner: &Path, now_ms: u64) {
        let Ok(dir) = local_store_dir(owner) else { return };
        if dir.is_dir() && self.stores.iter().all(|store| store.dir != dir) {
            self.store_at(dir.clone());
            self.adopt_store(dir, now_ms);
            self.tidied = None;
        }
    }

    fn adopt_store(&mut self, dir: PathBuf, now_ms: u64) {
        for file in left_behind_in(&dir) {
            self.adopt(file, now_ms);
        }
        for (file, _) in copies_in(&dir).filter(|(file, _)| is_unsaved(file)) {
            self.report(
                format!(
                    "Text that is in no note is in {}. Zinc keeps it until you delete it",
                    file.display()
                ),
                file,
            );
        }
    }

    /// Check a file an earlier run left behind, see [`is_left_behind`].
    pub fn adopt(&mut self, file: PathBuf, now_ms: u64) {
        let name = file.file_name().unwrap_or_default();
        if !name.as_encoded_bytes().starts_with(DISPLACED_PREFIX.as_bytes()) {
            remove_if_old(&file);
            return;
        }
        let hash = |at: usize| {
            let digits = name.to_str()?.get(DISPLACED_PREFIX.len()..)?.get(at..at + 16)?;
            u64::from_str_radix(digits, 16).ok()
        };
        let (Some(old), Some(new)) = (hash(0), hash(17)) else {
            return;
        };
        if !file.exists() || self.displaced.iter().any(|d| d.file == file) {
            return;
        }
        let (note, unchecked) = read_note_name(&file).unzip();
        let other = twin(&file);
        if let Some(note) = &note
            && other.exists()
            && !note.exists()
        {
            // The new text has not taken the note's place: the note is the other one of the two.
            let is_new = |path: &Path| fs::read(path).is_ok_and(|text| fnv1a_hash(&text) == new);
            let (taken, unused) = if is_new(&file) { (&other, &file) } else { (&file, &other) };
            self.give_back(note, taken);
            if note.exists() && is_new(unused) {
                discard(unused);
            }
            if !file.exists() || !note.exists() {
                return;
            }
        }
        self.displaced.push(Displaced {
            owner: PathBuf::new(),
            note,
            file,
            known: vec![old, new],
            unchecked: unchecked.flatten(),
            since_ms: now_ms,
        });
    }

    /// When [`NoteWriter::settle`] has something to do next.
    pub fn next_ms(&self) -> Option<u64> {
        let since = self.displaced.iter().map(|d| d.since_ms).min()?;
        Some(since + KEEP_DISPLACED_MS)
    }

    /// Delete the replaced files that are old enough, unless somebody wrote into them or still can.
    /// `permit` says whether a note of that folder or document may still be changed. Returns what
    /// the user was not told yet.
    pub fn settle<P>(
        &mut self,
        now_ms: u64,
        permit: impl Fn(&Path) -> Option<P>,
    ) -> Vec<String> {
        let (ripe, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.displaced)
            .into_iter()
            .partition(|d| d.is_ripe(now_ms));
        self.displaced = waiting;
        // Asked first: what is read after the last program closed a file is final.
        let are_open = which_are_open(&ripe.iter().map(|d| d.file.as_path()).collect::<Vec<_>>());
        for (mut displaced, is_open) in ripe.into_iter().zip(are_open) {
            match fs::read(&displaced.file) {
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    // Without its folder, the drive is not there.
                    if displaced.file.parent().is_some_and(Path::is_dir) {
                        self.check_note(&mut displaced);
                        discard(&displaced.file);
                    }
                }
                Ok(text) if displaced.knows(&text) => {
                    // Zinc's own text is no copy of anything.
                    let is_own = fnv1a_hash(&text) == displaced.known[1];
                    if !is_open && (is_own || self.check_note(&mut displaced)) {
                        discard(&displaced.file);
                    } else {
                        displaced.since_ms = now_ms;
                        self.displaced.push(displaced);
                    }
                }
                _ => {
                    let permit = permit(&displaced.owner);
                    self.place(displaced, permit.is_some(), now_ms);
                }
            }
        }
        let new = self.reports[self.returned..].iter().map(|r| r.message.clone()).collect();
        self.returned = self.reports.len();
        new
    }
}

impl Drop for NoteWriter {
    /// Closing Zinc does not wait for the last check. What it does not get to is checked by the
    /// next run ([`NoteWriter::adopt`]), which also tells the user about text put aside here.
    fn drop(&mut self) {
        if self.displaced.is_empty() {
            return;
        }
        let displaced = std::mem::take(&mut self.displaced);
        let dir = self.stores[0].dir.clone();
        let checked = std::thread::Builder::new()
            .name("zn-cite-tidy".to_owned())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(KEEP_DISPLACED_MS));
                let mut last = Self::new(dir);
                last.displaced = displaced;
                // Nothing may be watched any more, so no note is changed.
                last.settle(u64::MAX, |_| None::<()>);
                // Files that are still open are left to the next run.
                last.displaced.clear();
            });
        if let Err(err) = checked {
            log::warn!("cite watch: replaced files stay until the next start: {err}");
        }
    }
}

fn file_name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name().unwrap_or_default().to_string_lossy()
}

fn with_ending(path: &Path, ending: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(ending);
    PathBuf::from(name)
}

/// The two names a replaced file goes back and forth between: `...-7` and `...-7b`.
fn twin(file: &Path) -> PathBuf {
    let name = file.to_str().and_then(|name| name.strip_suffix('b'));
    name.map_or_else(|| with_ending(file, "b"), PathBuf::from)
}

/// Which file it is, whatever it is called: the drive and a number on it.
type FileId = (u64, u64);

fn read_with_id(path: &Path) -> io::Result<(Vec<u8>, FileId)> {
    let mut file = File::open(path)?;
    let id = file_id(&file)?;
    let mut text = Vec::new();
    file.read_to_end(&mut text)?;
    Ok((text, id))
}

/// The words and signs of a text, as hashes. White space does not count.
fn tokens(text: &str) -> Vec<u64> {
    let mut tokens = Vec::with_capacity(text.len() / 4);
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let word = rest.bytes().take_while(u8::is_ascii_alphanumeric).count();
        let (token, after) = rest.split_at(word.max(first.len_utf8()));
        if !first.is_whitespace() {
            tokens.push(fnv1a_hash(token.as_bytes()));
        }
        rest = after;
    }
    tokens
}

fn token_counts(tokens: &[u64]) -> HashMap<u64, u32> {
    let mut counts = HashMap::with_capacity(tokens.len());
    for token in tokens {
        *counts.entry(*token).or_default() += 1;
    }
    counts
}

/// Whether `text` can be made from `now` by taking things out.
fn contains_in_order(now: &[u64], text: impl IntoIterator<Item = u64>) -> bool {
    let mut now = now.iter();
    text.into_iter().all(|token| now.any(|&there| there == token))
}

fn token_edits(old: &[u8], new: &[u8]) -> Vec<TokenCount> {
    let (Ok(old), Ok(new)) = (str::from_utf8(old), str::from_utf8(new)) else {
        return Vec::new();
    };
    let (old, new) = (token_counts(&tokens(old)), token_counts(&tokens(new)));
    let count = |counts: &HashMap<u64, u32>, token| counts.get(token).copied().unwrap_or(0);
    let gone = old.keys().filter(|token| !new.contains_key(token));
    new.keys()
        .chain(gone)
        .map(|token| TokenCount {
            token: *token,
            old: count(&old, token),
            new: count(&new, token),
        })
        .filter(|edit| edit.old != edit.new)
        .collect()
}

/// What stands in [`note_name_file`]: the original, the file Zinc made and its edits, one line
/// each and empty once the note was read back, and then the note.
fn note_name_text(note: &Path, unchecked: Option<&Unchecked>) -> Vec<u8> {
    let mut text = String::new();
    if let Some(Unchecked { original, placed, edits }) = unchecked {
        text.push_str(&file_name(original));
        text.push('\n');
        if let Some((drive, number)) = placed {
            text.push_str(&format!("{drive:x} {number:x}"));
        }
        text.push('\n');
        for TokenCount { token, old, new } in edits {
            text.push_str(&format!("{token:x} {old:x} {new:x} "));
        }
        text.push('\n');
    } else {
        text.push_str("\n\n\n");
    }
    // Without a name that can be written down, the next run keeps the text and says so.
    text.push_str(note.to_str().unwrap_or_default());
    text.into_bytes()
}

/// The note that the replaced file `file` belongs to, and what is to check there.
fn read_note_name(file: &Path) -> Option<(PathBuf, Option<Unchecked>)> {
    let text = fs::read_to_string(note_name_file(file)).ok()?;
    let mut parts = text.splitn(4, '\n');
    let (original, placed, edits, note) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if note.is_empty() {
        return None;
    }
    let numbers = |text: &str| -> Option<Vec<u64>> {
        text.split_whitespace().map(|number| u64::from_str_radix(number, 16).ok()).collect()
    };
    let unchecked = (!original.is_empty()).then(|| Unchecked {
        original: file.with_file_name(original),
        placed: numbers(placed).and_then(|id| Some((*id.first()?, *id.get(1)?))),
        edits: numbers(edits)
            .unwrap_or_default()
            .chunks_exact(3)
            .map(|edit| TokenCount {
                token: edit[0],
                old: edit[1] as u32,
                new: edit[2] as u32,
            })
            .collect(),
    });
    Some((PathBuf::from(note), unchecked))
}

/// The file that says which note a replaced file belongs to.
fn note_name_file(file: &Path) -> PathBuf {
    let first = file.to_str().and_then(|name| name.strip_suffix('b'));
    with_ending(first.map_or(file, Path::new), ".note")
}

/// Whether `name` is a file Zinc made and may have left there: a replaced file, a new text, or an
/// unfinished cited copy ([`crate::atomic_write_bytes`]).
pub fn is_left_behind(name: &OsStr) -> bool {
    let name_bytes = name.as_encoded_bytes();
    name_bytes.starts_with(UNFINISHED_PREFIX.as_bytes())
        || (name_bytes.starts_with(DISPLACED_PREFIX.as_bytes()) && !name_bytes.ends_with(b".note"))
        || is_watch_temp(name)
}

/// `.zinc-watch-tmp-<process>-<number>`
fn is_watch_temp(name: &OsStr) -> bool {
    let numbers = name.to_str().and_then(|n| n.strip_prefix(".zinc-watch-tmp-"));
    numbers.and_then(|n| n.split_once('-')).is_some_and(|parts| {
        [parts.0, parts.1]
            .iter()
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Remove an unfinished copy nobody can be writing any more.
fn remove_if_old(path: &Path) {
    let age = fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| SystemTime::now().duration_since(at).ok());
    if age.is_some_and(|age| age > OLD_TEMP) {
        remove(path);
    }
}

/// The files of [`is_left_behind`] directly in `folder`.
pub fn left_behind_in(folder: &Path) -> Vec<PathBuf> {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| is_left_behind(&entry.file_name()))
        .map(|entry| entry.path())
        .collect()
}

fn remove(path: &Path) {
    if let Err(err) = fs::remove_file(path)
        && err.kind() != ErrorKind::NotFound
    {
        log::warn!("cite watch: cannot remove {}: {err}", path.display());
    }
}

/// Remove a replaced file or an unused new text.
fn discard(file: &Path) {
    remove(file);
    if !twin(file).exists() {
        remove(&note_name_file(file));
    }
}

// -----------------------------------------------------------------------------
// Originals
// -----------------------------------------------------------------------------

impl Store {
    fn is_full(&self) -> bool {
        self.unsaved > MAX_ORIGINALS_BYTES
    }

    fn why_full(&self) -> String {
        format!(
            "Zinc updates no notes, documents or cited copies for now, because texts that are in no \
             note take more than {} MB. Look through the files with \"unsaved\" in their name in {} and \
             delete what you do not need",
            MAX_ORIGINALS_BYTES / (1024 * 1024),
            self.dir.display()
        )
    }

    fn prune(&mut self) {
        self.unpruned = 0;
        self.unsaved = prune(&self.dir, KEEP_ORIGINALS, MAX_ORIGINALS_BYTES);
        for file in left_behind_in(&self.dir) {
            let is_replaced = file_name(&file).starts_with(DISPLACED_PREFIX);
            if !is_replaced {
                remove_if_old(&file);
            }
        }
        // What a crash left of a file that says where another one belongs.
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = file_name(&path);
            if let Some(file) = name.strip_suffix(".note")
                && file.starts_with(DISPLACED_PREFIX)
            {
                let file = path.with_file_name(file);
                if !file.exists() && !twin(&file).exists() {
                    remove_if_old(&path);
                }
            }
        }
    }
}

fn local_store_dir(owner: &Path) -> io::Result<PathBuf> {
    let owner = fs::canonicalize(owner)?;
    let root = if owner.is_dir() {
        &owner
    } else {
        owner.parent().unwrap_or(&owner)
    };
    Ok(root.join(LOCAL_STORE))
}

/// Make a folder only this user can look into.
fn make_private_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    #[cfg(windows)]
    if dir.ends_with(LOCAL_STORE) {
        hide(dir);
    }
    Ok(())
}

/// `Paper (2026-12-22T19-04-05.123Z 1a2b3c4d-7).md`: when, which folder, and a counter.
fn write_copy(dir: &Path, note: &Path, text: &[u8], mark: &str) -> io::Result<PathBuf> {
    let stem = note.file_stem().unwrap_or_default().to_string_lossy();
    let stem: String = stem.chars().take(60).collect();
    let millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64);
    let now = format_iso_utc(millis);
    let folder = fnv1a_hash(note.as_os_str().as_encoded_bytes()) as u32;
    let extension = note
        .extension()
        .map_or_else(String::new, |ext| format!(".{}", ext.to_string_lossy()));
    let path = dir.join(format!(
        "{stem} ({} {folder:08x}-{}{mark}){extension}",
        now.replace(':', "-"),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = create_private(&path)?;
    let written = file.write_all(text).and_then(|()| file.sync_all());
    if let Err(err) = written {
        remove(&path);
        return Err(err);
    }
    Ok(path)
}

/// `Paper (… 1a2b3c4d-7).md` as `Paper (… 1a2b3c4d-7 unsaved).md`.
fn with_unsaved_mark(copy: &Path) -> PathBuf {
    let stem = copy.file_stem().unwrap_or_default().to_string_lossy();
    let mut name = format!("{}{UNSAVED_MARK})", stem.strip_suffix(')').unwrap_or(&stem));
    if let Some(extension) = copy.extension() {
        name.push('.');
        name.push_str(&extension.to_string_lossy());
    }
    copy.with_file_name(name)
}

/// The originals in `dir` of notes that were not read back yet.
fn needed_originals(dir: &Path) -> HashSet<PathBuf> {
    left_behind_in(dir)
        .iter()
        .filter_map(|file| Some(read_note_name(file)?.1?.original))
        .collect()
}

fn is_unsaved(copy: &Path) -> bool {
    let stem = copy.file_stem().unwrap_or_default().as_encoded_bytes();
    let stem = stem.strip_suffix(b")").unwrap_or_default();
    stem.ends_with(UNSAVED_MARK.as_bytes())
}

/// The copies [`write_copy`] made in `dir`.
fn copies_in(dir: &Path) -> impl Iterator<Item = (PathBuf, Metadata)> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !entry.file_name().as_encoded_bytes().starts_with(b".zinc-"))
        .filter_map(|entry| {
            let meta = entry.metadata().ok().filter(Metadata::is_file)?;
            Some((entry.path(), meta))
        })
}

fn unsaved_bytes(dir: &Path) -> u64 {
    let unsaved = copies_in(dir).filter(|(path, _)| is_unsaved(path));
    unsaved.map(|(_, meta)| meta.len()).sum()
}

/// Remove originals older than `max_age`, then the oldest ones until no more than `max_bytes` are
/// left. Text that is in no note stays, and so does the original of a note that was not read back
/// since. Returns how much there is of the first.
fn prune(dir: &Path, max_age: Duration, max_bytes: u64) -> u64 {
    let mut unsaved = 0;
    let needed = needed_originals(dir);
    let mut copies: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for (path, meta) in copies_in(dir) {
        if is_unsaved(&path) {
            unsaved += meta.len();
        } else if let Ok(modified) = meta.modified() {
            copies.push((modified, meta.len(), path));
        }
    }
    copies.sort_unstable_by(|a, b| b.cmp(a));
    let now = SystemTime::now();
    let mut total = unsaved;
    for (modified, len, path) in copies {
        total += len;
        let age = now.duration_since(modified).unwrap_or_default();
        if (age > max_age || total > max_bytes) && !needed.contains(&path) {
            remove(&path);
        }
    }
    unsaved
}

fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_GENERIC_READ, FILE_GENERIC_WRITE, WRITE_DAC,
        };
        let access = FILE_GENERIC_READ | FILE_GENERIC_WRITE | WRITE_DAC;
        std::os::windows::fs::OpenOptionsExt::access_mode(&mut options, access);
    }
    options.open(path)
}

/// Make `temp` the finished new version of `note`; returns its `(mtime_nanos, byte_len)` and what
/// there is to check later.
fn prepare(
    temp: &Path,
    change: &Change<'_>,
    note: &Path,
    original: &Path,
) -> io::Result<((u128, u64), Unchecked)> {
    // Under another name until it is complete, so a crash does not leave half a text that looks
    // like somebody's save.
    let unfinished = temp.with_file_name(format!(
        "{UNFINISHED_PREFIX}{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let prepared = write_like(&unfinished, change.new, note).and_then(|(stamp, id)| {
        let unchecked = Unchecked {
            original: original.to_path_buf(),
            placed: Some(id),
            edits: token_edits(change.expected, change.new),
        };
        let mut file = create_private(&note_name_file(temp))?;
        file.write_all(&note_name_text(note, Some(&unchecked)))?;
        // Needed only where the note has no name for a moment ([`swap_in_two_steps`]).
        if cfg!(windows) {
            file.sync_all()?;
        }
        fs::rename(&unfinished, temp)?;
        Ok((stamp, unchecked))
    });
    if prepared.is_err() {
        remove(&unfinished);
        discard(temp);
    }
    prepared
}

/// Write and sync a new file with the owner, permissions and attributes of `note`.
fn write_like(path: &Path, text: &[u8], note: &Path) -> io::Result<((u128, u64), FileId)> {
    let source = File::open(note)?;
    let mut file = create_private(path)?;
    file.write_all(text)?;
    copy_attributes(&source, note, &file, path)?;
    file.sync_all()?;
    Ok((metadata_stamp(&file.metadata()?), file_id(&file)?))
}

/// Swap two files where the system cannot do that in one step: move the note away, then move the
/// other file there. In between, the note has no name for less than a millisecond. A program that
/// saves right then makes a new file, which stays: neither step goes over an existing file.
#[cfg(any(windows, test))]
fn swap_in_two_steps(note: &Path, other: &Path) -> io::Result<PathBuf> {
    let old = twin(other);
    // Both are opened first, because that can take long: virus scanners look at a new file then.
    let (leaving, coming) = (Movable::open(note)?, Movable::open(other)?);
    leaving.move_to(&old)?;
    match coming.move_to(note) {
        Ok(()) => Ok(old),
        Err(err) => {
            // Fails when there is a new file, or something is wrong: `trade_places` sees to it.
            let _ = leaving.move_to(note);
            Err(err)
        }
    }
}

/// Give `from` the name `to`, unless something has that name.
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    Movable::open(from)?.move_to(to)
}

// -----------------------------------------------------------------------------
// Per platform
// -----------------------------------------------------------------------------

/// A file that can get another name, unless something has that name.
#[cfg(unix)]
struct Movable(std::cell::RefCell<PathBuf>);

#[cfg(unix)]
impl Movable {
    fn open(path: &Path) -> io::Result<Self> {
        Ok(Self(path.to_path_buf().into()))
    }

    fn move_to(&self, to: &Path) -> io::Result<()> {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        let mut now = self.0.borrow_mut();
        renameat_with(CWD, now.as_path(), CWD, to, RenameFlags::NOREPLACE)?;
        *now = to.to_path_buf();
        Ok(())
    }
}

/// The same for Windows, which moves the file that was opened, whatever it is called by then.
#[cfg(windows)]
struct Movable(File);

#[cfg(windows)]
impl Movable {
    fn open(path: &Path) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
        use windows_sys::Win32::Storage::FileSystem::{DELETE, SYNCHRONIZE};
        // Shared with everybody for everything, which is what Rust does by default.
        let opened = OpenOptions::new().access_mode(DELETE | SYNCHRONIZE).open(path);
        opened.map(Self).map_err(|err| {
            if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) {
                return Error::new(ErrorKind::ResourceBusy, err);
            }
            err
        })
    }

    fn move_to(&self, to: &Path) -> io::Result<()> {
        use std::os::windows::ffi::OsStrExt as _;
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle,
        };
        let name: Vec<u16> = to.as_os_str().encode_wide().collect();
        let start = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
        // With room for the name and a zero after it, in words that keep the structure aligned.
        let size = size_of::<FILE_RENAME_INFO>() + size_of_val(&name[..]);
        let mut buffer = vec![0_usize; size.div_ceil(size_of::<usize>())];
        let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        // SAFETY: `buffer` is aligned for the structure and holds it and the name. All zeros mean
        // that nothing is replaced and the name is a whole path. The handle is open.
        let done = unsafe {
            (*info).FileNameLength = size_of_val(&name[..]) as u32;
            let place = info.cast::<u8>().add(start).cast::<u16>();
            std::ptr::copy_nonoverlapping(name.as_ptr(), place, name.len());
            SetFileInformationByHandle(
                self.0.as_raw_handle(),
                FileRenameInfo,
                info.cast(),
                size as u32,
            )
        };
        if done == 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(windows)]
fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    path.as_os_str().encode_wide().chain([0]).collect()
}

#[cfg(windows)]
fn hide(dir: &Path) {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
    // SAFETY: the name ends in a zero and outlives the call.
    if unsafe { SetFileAttributesW(wide(dir).as_ptr(), FILE_ATTRIBUTE_HIDDEN) } == 0 {
        log::debug!("cite watch: cannot hide {}: {}", dir.display(), Error::last_os_error());
    }
}

/// Whether another program has a note open for writing. Zinc must not have it open itself.
#[cfg(unix)]
fn is_open_in_another_program(note: &Path) -> bool {
    is_open_elsewhere(note)
}

/// Whether another program has a note open. Windows does not say whether for writing. Unlike
/// [`is_open_elsewhere`], asking never makes a save of that program fail.
#[cfg(windows)]
fn is_open_in_another_program(note: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Wdk::Storage::FileSystem::{
        FileProcessIdsUsingFileInformation, NtQueryInformationFile,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    // This access does not take part in sharing.
    let Ok(file) = OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).open(note) else {
        return false;
    };
    // A count, then the processes.
    let mut list = [0_usize; 65];
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open, and the size is that of the buffer.
    let result = unsafe {
        NtQueryInformationFile(
            file.as_raw_handle(),
            &mut status,
            list.as_mut_ptr().cast(),
            size_of_val(&list) as u32,
            FileProcessIdsUsingFileInformation,
        )
    };
    // Drives that cannot answer leave it to what happens after the swap.
    let count = if result == 0 { list[0] & 0xffff_ffff } else { 0 };
    let own = std::process::id() as usize;
    list[1..].iter().take(count).any(|&pid| pid != own)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn is_open_elsewhere(path: &Path) -> bool {
    which_are_open(&[path])[0]
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn which_are_open(files: &[&Path]) -> Vec<bool> {
    files.iter().map(|file| is_open_elsewhere(file)).collect()
}

/// Which files another program has open for writing. Looks through everything that is open once,
/// which takes some milliseconds. Programs of other users stay unseen.
#[cfg(all(unix, not(target_os = "macos")))]
fn which_are_open(files: &[&Path]) -> Vec<bool> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let mut are_open = vec![false; files.len()];
    let named: HashMap<&OsStr, (usize, Metadata)> = files
        .iter()
        .enumerate()
        .filter_map(|(at, file)| Some((file.file_name()?, (at, fs::metadata(file).ok()?))))
        .collect();
    if named.is_empty() {
        return are_open;
    }
    let entries = |folder: &Path| fs::read_dir(folder).into_iter().flatten().flatten();
    let handles = entries(Path::new("/proc"))
        .filter(|process| process.file_name().as_encoded_bytes()[0].is_ascii_digit())
        .flat_map(|process| entries(&process.path().join("fd")));
    for handle in handles {
        // The link shows how the file was opened, and leads to it whatever it is called now.
        let Ok(target) = fs::read_link(handle.path()) else { continue };
        let Some((at, meta)) = target.file_name().and_then(|name| named.get(name)) else {
            continue;
        };
        are_open[*at] |= handle
            .metadata()
            .is_ok_and(|link| link.permissions().mode() & 0o200 != 0)
            && fs::metadata(handle.path())
                .is_ok_and(|file| (file.dev(), file.ino()) == (meta.dev(), meta.ino()));
    }
    are_open
}

/// Whether another program has `path` open. macOS does not say whether for writing.
#[cfg(target_os = "macos")]
fn is_open_elsewhere(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    unsafe extern "C" {
        fn proc_listpidspath(
            kind: u32,
            kind_info: u32,
            path: *const std::ffi::c_char,
            flags: u32,
            buffer: *mut std::ffi::c_void,
            size: std::ffi::c_int,
        ) -> std::ffi::c_int;
    }
    const PROC_ALL_PIDS: u32 = 1;
    const EXCLUDE_EVENT_ONLY: u32 = 2;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut pids = [0_i32; 64];
    // SAFETY: the path ends in a zero, and the size is that of the buffer.
    let bytes = unsafe {
        proc_listpidspath(
            PROC_ALL_PIDS,
            0,
            path.as_ptr(),
            EXCLUDE_EVENT_ONLY,
            pids.as_mut_ptr().cast(),
            size_of_val(&pids) as std::ffi::c_int,
        )
    };
    let count = usize::try_from(bytes).unwrap_or(0) / size_of::<i32>();
    pids.iter().take(count).any(|&pid| pid != 0)
}

/// Whether another program has a replaced file open for writing: Windows then refuses to open it for
/// someone who does not allow that. Not for notes, where a save at the same moment would fail.
#[cfg(windows)]
fn is_open_elsewhere(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
    let opened = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .open(path);
    opened.is_err_and(|err| err.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32))
}

#[cfg(unix)]
fn link_count(_file: &File, meta: &Metadata) -> io::Result<u64> {
    Ok(std::os::unix::fs::MetadataExt::nlink(meta))
}

/// Whether what `file` holds is as safe in `dir` as where it is: on the same drive and, when it is
/// encrypted on its own, encrypted there too.
#[cfg(unix)]
fn is_as_private(file: &File, meta: &Metadata, dir: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;
    let same_drive = meta.dev() == fs::metadata(dir)?.dev();
    Ok(same_drive && (!is_encrypted(file) || is_encrypted(&File::open(dir)?)))
}

#[cfg(target_os = "linux")]
fn is_encrypted(file: &File) -> bool {
    use rustix::fs::{AtFlags, StatxAttributes, StatxFlags, statx};
    statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::BASIC_STATS)
        .is_ok_and(|stat| stat.stx_attributes.contains(StatxAttributes::ENCRYPTED))
}

// Folders are not encrypted on their own there.
#[cfg(all(unix, not(target_os = "linux")))]
fn is_encrypted(_file: &File) -> bool {
    false
}

/// Swap two files of one drive in one step. Returns where the one that was at `note` is now.
#[cfg(unix)]
fn swap_files(note: &Path, other: &Path) -> io::Result<PathBuf> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use rustix::io::Errno;
    match renameat_with(CWD, note, CWD, other, RenameFlags::EXCHANGE) {
        Ok(()) => Ok(other.to_path_buf()),
        // The last two are one number on Linux and two on macOS.
        Err(err)
            if [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&err) =>
        {
            Err(Error::new(
                ErrorKind::Unsupported,
                "this drive cannot swap two files in one step, so Zinc does not write to it",
            ))
        }
        Err(err) => Err(err.into()),
    }
}

#[cfg(unix)]
fn copy_attributes(source: &File, _: &Path, target: &File, _: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, fchown};
    let meta = source.metadata()?;
    let own = target.metadata()?;
    if (own.uid(), own.gid()) != (meta.uid(), meta.gid()) {
        fchown(target, Some(meta.uid()), Some(meta.gid())).map_err(|err| {
            Error::new(err.kind(), "the file belongs to another user or group")
        })?;
    }
    target.set_permissions(meta.permissions())?;
    copy_extended(source, &meta, target);
    Ok(())
}

/// Copy extended attributes, which also hold access lists. Some belong to the system and cannot be
/// set, so each one is tried on its own.
#[cfg(all(unix, not(target_os = "macos")))]
fn copy_extended(source: &File, _meta: &Metadata, target: &File) {
    use rustix::fs::{XattrFlags, fgetxattr, flistxattr, fsetxattr};
    let mut names = vec![0_u8; 64 * 1024];
    let Ok(len) = flistxattr(source, &mut names[..]) else {
        return;
    };
    let mut value = vec![0_u8; 64 * 1024];
    for name in names[..len].split(|&b| b == 0).filter(|name| !name.is_empty()) {
        let copied = fgetxattr(source, name, &mut value[..])
            .and_then(|len| fsetxattr(target, name, &value[..len], XattrFlags::empty()));
        if let Err(err) = copied {
            log::debug!("cite watch: attribute {}: {err}", String::from_utf8_lossy(name));
        }
    }
}

/// Copy extended attributes (Finder tags), access lists and the creation time.
#[cfg(target_os = "macos")]
fn copy_extended(source: &File, meta: &Metadata, target: &File) {
    use rustix::fs::{CopyfileFlags, copyfile_state_alloc, copyfile_state_free, fcopyfile};
    use std::os::macos::fs::FileTimesExt as _;
    let copied = copyfile_state_alloc().and_then(|state| {
        // SAFETY: `state` was just allocated, is used by this one call and then freed once.
        unsafe {
            let copied = fcopyfile(source, target, state, CopyfileFlags::ACL | CopyfileFlags::XATTR);
            copied.and(copyfile_state_free(state))
        }
    });
    if let Err(err) = copied {
        log::debug!("cite watch: attributes: {err}");
    }
    if let Ok(created) = meta.created()
        && let Err(err) = target.set_times(fs::FileTimes::new().set_created(created))
    {
        log::debug!("cite watch: creation time: {err}");
    }
}

#[cfg(unix)]
fn file_id(file: &File) -> io::Result<FileId> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn file_id(file: &File) -> io::Result<FileId> {
    let info = file_information(file)?;
    let number = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((info.dwVolumeSerialNumber.into(), number))
}

#[cfg(windows)]
fn file_information(
    file: &File,
) -> io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open for as long as `file` lives, and `info` is a valid place to write.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(Error::last_os_error());
    }
    Ok(info)
}

#[cfg(windows)]
fn link_count(file: &File, _meta: &Metadata) -> io::Result<u64> {
    Ok(u64::from(file_information(file)?.nNumberOfLinks))
}

#[cfg(windows)]
fn is_as_private(file: &File, meta: &Metadata, dir: &Path) -> io::Result<bool> {
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ENCRYPTED, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
    };
    let dir = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?;
    let (file, dir) = (file_information(file)?, file_information(&dir)?);
    let is_encrypted = |attributes: u32| attributes & FILE_ATTRIBUTE_ENCRYPTED != 0;
    Ok(file.dwVolumeSerialNumber == dir.dwVolumeSerialNumber
        && (!is_encrypted(meta.file_attributes()) || is_encrypted(dir.dwFileAttributes)))
}

#[cfg(windows)]
fn swap_files(note: &Path, other: &Path) -> io::Result<PathBuf> {
    swap_in_two_steps(note, other)
}

#[cfg(windows)]
fn copy_attributes(
    source: &File,
    source_path: &Path,
    target: &File,
    target_path: &Path,
) -> io::Result<()> {
    use std::os::windows::fs::MetadataExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FileBasicInfo, SetFileInformationByHandle,
    };
    copy_access_list(source, target)?;
    copy_streams(source_path, target_path);
    let meta = source.metadata()?;
    // The times that are zero stay as they are.
    let info = FILE_BASIC_INFO {
        CreationTime: meta.creation_time() as i64,
        FileAttributes: meta.file_attributes(),
        ..FILE_BASIC_INFO::default()
    };
    // SAFETY: the handle is open, and the size is that of `info`.
    let done = unsafe {
        SetFileInformationByHandle(
            target.as_raw_handle(),
            FileBasicInfo,
            (&raw const info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Who may do what with the file. Without it, a note nobody else may read could become readable.
#[cfg(windows)]
fn copy_access_list(source: &File, target: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, SetKernelObjectSecurity,
    };
    let mut len = 0;
    // SAFETY: with no buffer this only says how large it has to be.
    unsafe {
        GetKernelObjectSecurity(
            source.as_raw_handle(),
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut len,
        );
    }
    // Of words, because the system wants it aligned.
    let mut list = vec![0_usize; (len as usize).div_ceil(size_of::<usize>())];
    // SAFETY: the handles are open and the buffer has the size that was asked for.
    let done = unsafe {
        GetKernelObjectSecurity(
            source.as_raw_handle(),
            DACL_SECURITY_INFORMATION,
            list.as_mut_ptr().cast(),
            len,
            &mut len,
        ) != 0
            && SetKernelObjectSecurity(
                target.as_raw_handle(),
                DACL_SECURITY_INFORMATION,
                list.as_mut_ptr().cast(),
            ) != 0
    };
    if done { Ok(()) } else { Err(Error::last_os_error()) }
}

/// Copy the alternate streams of a file, such as where it was downloaded from.
#[cfg(windows)]
fn copy_streams(source: &Path, target: &Path) {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard,
        WIN32_FIND_STREAM_DATA,
    };
    let source_w = wide(source);
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let place = (&raw mut data).cast::<std::ffi::c_void>();
    // SAFETY: the name ends in a zero, and `data` is what this level of information fills.
    let search = unsafe { FindFirstStreamW(source_w.as_ptr(), FindStreamInfoStandard, place, 0) };
    if search == INVALID_HANDLE_VALUE {
        return;
    }
    loop {
        let len = data.cStreamName.iter().position(|&c| c == 0).unwrap_or(0);
        let name = String::from_utf16_lossy(&data.cStreamName[..len]);
        // `::$DATA` is the text itself.
        if !name.starts_with("::") {
            let copied = fs::read(with_ending(source, &name))
                .and_then(|stream| fs::write(with_ending(target, &name), stream));
            if let Err(err) = copied {
                log::debug!("cite watch: stream {name}: {err}");
            }
        }
        // SAFETY: the search is open, and `data` is still there.
        if unsafe { FindNextStreamW(search, place) } == 0 {
            break;
        }
    }
    // SAFETY: opened above and closed once.
    unsafe { FindClose(search) };
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "zn-note-write-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(dir.join("vault")).unwrap();
            Self(dir)
        }

        fn note(&self) -> PathBuf {
            self.0.join("vault/Note.md")
        }

        fn writer(&self) -> NoteWriter {
            NoteWriter::new(self.0.join("originals"))
        }

        fn vault_files(&self) -> usize {
            fs::read_dir(self.0.join("vault")).unwrap().count()
        }

        fn originals(&self) -> Vec<String> {
            let mut texts: Vec<String> = copies_in(&self.0.join("originals"))
                .map(|(path, _)| fs::read_to_string(path).unwrap())
                .collect();
            texts.sort();
            texts
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn change(note: &Path) -> Change<'_> {
        Change {
            owner: note,
            note,
            expected: b"as read",
            new: b"new",
            now_ms: 0,
        }
    }

    fn replace(writer: &mut NoteWriter, note: &Path) -> io::Result<Replaced> {
        writer.replace(&change(note), || Some(()))
    }

    #[test]
    fn a_save_right_before_the_swap_stays_in_the_note() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut writer = dir.writer();
        let calls = AtomicU64::new(0);
        writer.swap = Box::new(move |note, other| {
            if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                fs::write(note, "typed").unwrap();
            }
            swap_files(note, other)
        });
        let replaced = replace(&mut writer, &dir.note()).unwrap();
        assert!(matches!(replaced, Replaced::Changed));
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "typed");
        assert_eq!(dir.vault_files(), 1);
    }

    const SWAPS: [(&str, fn(&Path, &Path) -> io::Result<PathBuf>); 2] =
        [("the system's swap", swap_files), ("two steps", swap_in_two_steps)];

    /// Other programs save `writers` times right at the swap. Returns in how many of the rounds the
    /// newest text is not in the note; it is then with the originals and the user was told.
    fn save_at_the_swap(
        swap: fn(&Path, &Path) -> io::Result<PathBuf>,
        writers: u64,
        by_renaming: bool,
        rounds: u64,
    ) -> u64 {
        use std::sync::{Arc, Mutex};
        let dir = Dir::new();
        let note = dir.note();
        let newest = Arc::new(Mutex::new(String::new()));
        let saves = Arc::new(Mutex::new(Vec::new()));
        let turn = Arc::new(AtomicU64::new(0));
        let mut writer = dir.writer();
        writer.swap = {
            let (newest, saves, turn) = (newest.clone(), saves.clone(), turn.clone());
            Box::new(move |note, other| {
                // Only at the first swap of a round; Zinc may swap back.
                let round = turn.swap(u64::MAX, Ordering::Relaxed);
                if round != u64::MAX {
                    for k in 0..writers {
                        let (note, newest) = (note.to_path_buf(), newest.clone());
                        let delay = Duration::from_nanos((round * 7919 * (k + 1)) % 120_000);
                        saves.lock().unwrap().push(std::thread::spawn(move || {
                            let started = std::time::Instant::now();
                            while started.elapsed() < delay {}
                            let text = format!("writer {k} round {round}");
                            let temp = note.with_file_name(format!("save-{k}"));
                            if by_renaming {
                                fs::write(&temp, &text).unwrap();
                            }
                            let mut newest = newest.lock().unwrap();
                            if by_renaming {
                                fs::rename(&temp, &note).unwrap();
                            } else {
                                fs::write(&note, &text).expect("a save of another program failed");
                            }
                            *newest = text;
                        }));
                    }
                    let started = std::time::Instant::now();
                    while started.elapsed() < Duration::from_micros(round % 90) {}
                }
                swap(note, other)
            })
        };
        let mut aside = 0;
        for round in 0..rounds {
            fs::write(&note, "as read").unwrap();
            let _ = fs::remove_dir_all(dir.0.join("originals"));
            turn.store(round, Ordering::Relaxed);
            // Zinc leaves a note alone that a virus scanner has open, which happens to new files.
            while matches!(replace(&mut writer, &note), Ok(Replaced::InUse))
                && turn.load(Ordering::Relaxed) == round
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            for save in saves.lock().unwrap().drain(..) {
                save.join().unwrap();
            }
            let mut told = Vec::new();
            for n in 1.. {
                told.extend(writer.settle(n * KEEP_DISPLACED_MS, |_| Some(())));
                if writer.displaced.is_empty() {
                    break;
                }
            }
            let newest = newest.lock().unwrap();
            if fs::read_to_string(&note).unwrap() != *newest {
                assert!(writers > 1, "round {round}: the only save is not in the note");
                assert!(dir.originals().contains(&newest), "round {round}: lost {newest}");
                assert!(!told.is_empty(), "round {round}: the user was not told");
                aside += 1;
            }
            assert_eq!(dir.vault_files(), 1, "round {round}");
        }
        aside
    }

    fn save_at_every_swap(rounds: u64) {
        std::thread::scope(|scope| {
            for (name, swap) in SWAPS {
                for (writers, by_renaming) in [(1, false), (1, true), (2, false), (2, true)] {
                    scope.spawn(move || {
                        let aside = save_at_the_swap(swap, writers, by_renaming, rounds);
                        println!(
                            "AT SWAP {name}, {writers} saves, by renaming {by_renaming}: the newest \
                             text went to the originals in {aside} of {rounds} rounds"
                        );
                    });
                }
            }
        });
    }

    #[test]
    fn no_save_is_lost_whenever_it_happens() {
        save_at_every_swap(40);
    }

    /// `cargo test -p zn-services --lib four_thousand -- --ignored --nocapture`
    #[test]
    #[ignore = "takes minutes"]
    fn no_save_is_lost_in_four_thousand_rounds() {
        save_at_every_swap(4_000);
    }

    #[test]
    fn of_two_saves_around_the_swap_the_newer_one_stays_in_the_note() {
        for (_, swap) in SWAPS {
            let dir = Dir::new();
            fs::write(dir.note(), "as read").unwrap();
            let mut writer = dir.writer();
            let calls = AtomicU64::new(0);
            writer.swap = Box::new(move |note, other| {
                let text = ["older", "newer"].get(calls.fetch_add(1, Ordering::Relaxed) as usize);
                if let Some(text) = text {
                    std::thread::sleep(Duration::from_millis(20));
                    fs::write(note, text).unwrap();
                }
                swap(note, other)
            });
            assert!(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::Changed)));
            assert_eq!(fs::read_to_string(dir.note()).unwrap(), "newer");
            assert_eq!(dir.originals(), ["as read", "older"]);
            assert_eq!(writer.settle(KEEP_DISPLACED_MS, |_| Some(())).len(), 1);
        }
    }

    #[test]
    fn a_program_that_still_writes_after_its_text_was_put_aside_loses_nothing() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut writer = dir.writer();
        let mut open = replace_while_opening(&mut writer, &dir.note());
        open.write_all(b" line 1").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(dir.note(), "newer").unwrap();
        assert_eq!(writer.settle(KEEP_DISPLACED_MS, |_| None::<()>).len(), 1);
        open.write_all(b" line 2").unwrap();
        drop(open);
        assert_eq!(writer.settle(2 * KEEP_DISPLACED_MS, |_| None::<()>).len(), 1);
        assert_eq!(dir.originals(), ["as read", "as read line 1", "as read line 1 line 2"]);
        assert_eq!(writer.notices().len(), 2);
        assert!(left_behind_in(&dir.0.join("originals")).is_empty());
    }

    /// How often another program finds no note, or cannot save, while Zinc replaces it.
    #[test]
    fn reading_and_saving_almost_never_meet_the_gap_of_a_swap() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        for (name, swap) in SWAPS {
            let dir = Dir::new();
            fs::write(dir.note(), "as read").unwrap();
            let mut writer = dir.writer();
            writer.swap = Box::new(swap);
            let stop = Arc::new(AtomicBool::new(false));
            let reader = std::thread::spawn({
                let (note, stop) = (dir.note(), stop.clone());
                move || {
                    let (mut opened, mut missing, mut denied) = (0_u32, 0_u32, 0_u32);
                    let mut other = Vec::new();
                    let mut gone_since: Option<std::time::Instant> = None;
                    let mut gaps = Vec::new();
                    while !stop.load(Ordering::Relaxed) {
                        match OpenOptions::new().read(true).write(true).open(&note) {
                            Ok(_) => {
                                opened += 1;
                                gaps.extend(gone_since.take().map(|since| since.elapsed()));
                            }
                            Err(err) if err.kind() == ErrorKind::NotFound => {
                                missing += 1;
                                gone_since.get_or_insert_with(std::time::Instant::now);
                            }
                            // ERROR_ACCESS_DENIED: seen once in 85,000 opens during the swaps.
                            // A file that Zinc keeps locked gives a sharing violation (32) instead.
                            Err(err) if cfg!(windows) && err.raw_os_error() == Some(5) => {
                                denied += 1;
                                gone_since.get_or_insert_with(std::time::Instant::now);
                            }
                            Err(err) => other.push(err.to_string()),
                        }
                    }
                    gaps.sort();
                    (opened, missing, denied, gaps, other)
                }
            });
            let mut done = 0;
            for _ in 0..50 {
                fs::write(dir.note(), "as read").unwrap();
                done += u32::from(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::Done(_))));
                writer.settle(u64::MAX, |_| Some(()));
            }
            stop.store(true, Ordering::Relaxed);
            let (opened, missing, denied, gaps, other) = reader.join().unwrap();
            println!(
                "GAP {name}: {done} of 50 replaced; opened {opened}, not there {missing} times, \
                 denied {denied} times in {} gaps (median {:?}, longest {:?}), refused {}: {:?}",
                gaps.len(),
                gaps.get(gaps.len() / 2),
                gaps.last(),
                other.len(),
                other.first()
            );
            assert!(other.is_empty(), "another program was refused: {:?}", other[0]);
            assert!(denied <= opened / 1000, "denied {denied} times, opened {opened} times");
            // Every gap ends: the note can be opened for writing again.
            OpenOptions::new().read(true).write(true).open(dir.note()).unwrap();

            // How long the whole swap takes while nobody else looks at the note.
            let mut file = data_dir(&dir).join("other");
            fs::write(&file, "new").unwrap();
            let mut took: Vec<_> = (0..200)
                .map(|_| {
                    let started = std::time::Instant::now();
                    file = swap(&dir.note(), &file).unwrap();
                    started.elapsed()
                })
                .collect();
            took.sort();
            println!("GAP {name}: a swap alone takes {:?}, at most {:?}", took[100], took[199]);
        }
    }

    /// Replace the note and return a handle that another program opened right before the swap.
    fn replace_while_opening(writer: &mut NoteWriter, note: &Path) -> File {
        let (send, opened) = std::sync::mpsc::channel();
        writer.swap = Box::new(move |note, other| {
            send.send(OpenOptions::new().append(true).open(note)?).unwrap();
            swap_files(note, other)
        });
        assert!(matches!(replace(writer, note), Ok(Replaced::Done(_))));
        writer.swap = Box::new(swap_files);
        opened.recv().unwrap()
    }

    #[test]
    fn a_note_another_program_has_open_for_writing_is_not_replaced() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut writer = dir.writer();
        // A shell that has the note open until it is told something.
        let (shell, script) = if cfg!(windows) {
            ("cmd", ["/C", "set /p x= >> Note.md"])
        } else {
            ("sh", ["-c", "read x >> Note.md"])
        };
        let mut other = std::process::Command::new(shell)
            .args(script)
            .current_dir(dir.0.join("vault"))
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        while !is_open_in_another_program(&dir.note()) {
            assert!(started.elapsed() < Duration::from_secs(20), "it is not seen");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::InUse)));
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "as read");
        drop(other.stdin.take());
        other.wait().unwrap();
        // One that only reads is no problem. macOS does not tell the two apart.
        let _reader = (!cfg!(target_os = "macos")).then(|| File::open(dir.note()).unwrap());
        assert!(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::Done(_))));
    }

    #[test]
    fn the_old_file_is_kept_for_as_long_as_it_is_open() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut writer = dir.writer();
        let mut open = replace_while_opening(&mut writer, &dir.note());
        for n in 1..=5 {
            assert!(writer.settle(n * KEEP_DISPLACED_MS, |_| Some(())).is_empty());
        }
        open.write_all(b", an hour later").unwrap();
        assert!(writer.settle(6 * KEEP_DISPLACED_MS, |_| Some(())).is_empty());
        open.write_all(b" and more").unwrap();
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "as read, an hour later and more");
        // Zinc's own version was the note until now, so it is followed as well.
        assert!(writer.settle(7 * KEEP_DISPLACED_MS, |_| Some(())).is_empty());
        assert!(left_behind_in(&dir.0.join("originals")).is_empty());
    }

    #[test]
    fn a_late_write_through_an_open_handle_returns_to_the_note() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut writer = dir.writer();
        let mut open = replace_while_opening(&mut writer, &dir.note());
        open.write_all(b" and typed late").unwrap();
        assert!(writer.settle(KEEP_DISPLACED_MS - 1, |_| Some(())).is_empty());
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "new");
        assert!(writer.settle(KEEP_DISPLACED_MS, |_| Some(())).is_empty());
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "as read and typed late");
        assert_eq!(dir.vault_files(), 1);
        assert_eq!(dir.originals(), ["as read"]);
    }

    #[test]
    fn a_late_write_is_kept_aside_when_the_note_changed_too_or_is_not_watched() {
        for watched in [true, false] {
            let dir = Dir::new();
            fs::write(dir.note(), "as read").unwrap();
            let mut writer = dir.writer();
            let mut open = replace_while_opening(&mut writer, &dir.note());
            open.write_all(b" late").unwrap();
            if watched {
                fs::write(dir.note(), "newer").unwrap();
            }
            let late = writer.settle(KEEP_DISPLACED_MS, |_| watched.then_some(()));
            assert_eq!(late.len(), 1);
            assert!(late[0].contains("originals"), "{}", late[0]);
            let now = fs::read_to_string(dir.note()).unwrap();
            assert_eq!(now, if watched { "newer" } else { "new" });
            assert_eq!(dir.originals(), ["as read", "as read late"]);
            assert_eq!(dir.vault_files(), 1);
        }
    }

    #[test]
    fn a_file_left_behind_by_a_crash_is_checked_by_the_next_run() {
        let dir = Dir::new();
        for (late, kept) in [("", &["as read"][..]), (" late", &["as read", "as read", "as read late"])] {
            fs::write(dir.note(), "as read").unwrap();
            let mut crashed = dir.writer();
            assert!(matches!(replace(&mut crashed, &dir.note()), Ok(Replaced::Done(_))));
            std::mem::forget(crashed);
            assert_eq!(dir.vault_files(), 1, "the replaced file is outside the vault");
            let [left] = &left_behind_in(&dir.0.join("originals"))[..] else {
                panic!("one file is left");
            };
            OpenOptions::new().append(true).open(left).unwrap().write_all(late.as_bytes()).unwrap();
            let mut next = dir.writer();
            next.adopt_own(0);
            next.adopt_own(0);
            // Nothing says that the folder it belongs to is still watched.
            let told = next.settle(KEEP_DISPLACED_MS, |owner| owner.exists().then_some(()));
            assert_eq!(told.len(), usize::from(!late.is_empty()));
            assert!(told.iter().all(|told| told.starts_with("Note.md: ")), "{told:?}");
            assert!(left_behind_in(&dir.0.join("originals")).is_empty());
            assert_eq!(dir.originals(), kept);
        }
    }

    #[test]
    fn nothing_is_written_where_files_cannot_be_swapped_or_the_original_cannot_be_kept() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut writer = dir.writer();
        writer.swap = Box::new(|_, _| Err(ErrorKind::Unsupported.into()));
        assert!(replace(&mut writer, &dir.note()).is_err());
        assert!(dir.originals().is_empty());
        let mut writer = NoteWriter::new(dir.note().join("not a folder"));
        assert!(replace(&mut writer, &dir.note()).is_err());
        let mut writer = dir.writer();
        let stopped = writer.replace(&change(&dir.note()), || None::<()>);
        assert!(matches!(stopped, Ok(Replaced::NotAllowed)));
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "as read");
        assert_eq!(dir.vault_files(), 1);
    }

    /// The original and the new text of a note are never on another drive than the note.
    fn assert_stays_on_its_drive(dir: &Dir, vault: &Path, mut writer: NoteWriter) {
        let note = vault.join("sub/Note.md");
        fs::create_dir_all(note.parent().unwrap()).unwrap();
        fs::write(&note, "as read").unwrap();
        let swap = std::mem::replace(&mut writer.swap, Box::new(swap_files));
        let data = dir.0.join("originals");
        writer.swap = Box::new(move |note, other| {
            assert!(is_without_texts(&data), "a copy on another drive");
            swap(note, other)
        });
        let change = Change { owner: vault, ..change(&note) };
        assert!(matches!(writer.replace(&change, || Some(())), Ok(Replaced::Done(_))));
        assert_eq!(fs::read_to_string(&note).unwrap(), "new");
        let local = vault.join(LOCAL_STORE);
        assert_eq!(left_behind_in(&local).len(), 1);
        assert!(is_without_texts(&data_dir(dir)));
        writer.settle(KEEP_DISPLACED_MS, |_| Some(()));
        let kept: Vec<_> = copies_in(&local).map(|(path, _)| fs::read_to_string(path).unwrap()).collect();
        assert_eq!(kept, ["as read"]);
        assert_eq!(fs::read_dir(&local).unwrap().count(), 1);
        // The next run looks after that folder too.
        let late = local.join(format!("{DISPLACED_PREFIX}{:016x}-{:016x}-1-1", 1, 2));
        fs::write(&late, "late").unwrap();
        let mut next = dir.writer();
        next.adopt_local(vault, 0);
        assert_eq!(next.settle(KEEP_DISPLACED_MS, |_| Some(())).len(), 1);
        assert!(!late.exists());
        assert!(is_without_texts(&data_dir(dir)));
    }

    fn data_dir(dir: &Dir) -> PathBuf {
        dir.0.join("originals")
    }

    /// Whether a data folder has nothing but the names of folders.
    fn is_without_texts(data: &Path) -> bool {
        fs::read_dir(data).unwrap().all(|entry| entry.unwrap().file_name() == LOCAL_STORES_LIST)
    }

    #[test]
    fn copies_beside_a_folder_that_is_not_watched_any_more_go_when_they_are_old() {
        let dir = Dir::new();
        let vault = dir.0.join("vault");
        let local = vault.join(LOCAL_STORE);
        fs::write(dir.note(), PLAN).unwrap();
        let local_writer = || {
            let mut writer = dir.writer();
            writer.as_private = |_, _, dir| Ok(dir.ends_with(LOCAL_STORE));
            writer
        };
        let mut writer = local_writer();
        let note = dir.note();
        let change = Change {
            owner: &vault,
            expected: PLAN.as_bytes(),
            new: NEW_PLAN.as_bytes(),
            ..change(&note)
        };
        assert!(matches!(writer.replace(&change, || Some(())), Ok(Replaced::Done(_))));
        writer.settle(KEEP_DISPLACED_MS, |_| Some(()));
        let unsaved = write_copy(&local, &dir.note(), b"only here", UNSAVED_MARK).unwrap();
        let age = |days: u64| {
            for (path, _) in copies_in(&local) {
                let time = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
                File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
            }
        };
        // A crash left this.
        let left = local.join(format!("{DISPLACED_PREFIX}1-1.note"));
        File::create(&left).unwrap().set_modified(SystemTime::now() - 2 * OLD_TEMP).unwrap();
        // Zinc starts again and again, and nobody mentions the folder.
        let restart = |day: u64| {
            let mut writer = local_writer();
            writer.adopt_own(0);
            writer.tidy(day);
            copies_in(&local).count()
        };
        age(29);
        assert_eq!(restart(1), 2);
        age(31);
        assert_eq!(restart(2), 1);
        assert!(unsaved.exists());
        fs::remove_file(unsaved).unwrap();
        assert_eq!(restart(3), 0);
        assert!(!local.exists() && !data_dir(&dir).join(LOCAL_STORES_LIST).exists());
    }

    #[test]
    fn a_note_never_leaves_its_drive() {
        let dir = Dir::new();
        let mut writer = dir.writer();
        writer.as_private = |_, _, dir| Ok(dir.ends_with(LOCAL_STORE));
        assert_stays_on_its_drive(&dir, &dir.0.join("vault"), writer);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_note_on_a_real_second_drive_never_leaves_it() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = Dir::new();
        let device = |path: &Path| fs::metadata(path).map(|meta| meta.dev()).ok();
        let shared = Path::new("/dev/shm");
        if device(shared).is_none() || device(shared) == device(&dir.0) {
            return;
        }
        let other = Dir(shared.join(dir.0.file_name().unwrap()));
        fs::create_dir_all(&other.0).unwrap();
        assert_stays_on_its_drive(&dir, &other.0, dir.writer());
    }

    #[test]
    fn a_note_whose_original_cannot_stay_on_its_drive_is_not_changed() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        // The folder cannot be made, or leads to yet another drive.
        for blocked in [true, false] {
            let local = dir.0.join("vault").join(LOCAL_STORE);
            if blocked {
                fs::write(&local, "a file").unwrap();
            }
            let mut writer = dir.writer();
            writer.as_private = |_, _, _| Ok(false);
            assert!(replace(&mut writer, &dir.note()).is_err());
            assert_eq!(fs::read_to_string(dir.note()).unwrap(), "as read");
            assert!(dir.originals().is_empty());
            if blocked {
                fs::remove_file(&local).unwrap();
            }
        }
    }

    /// The two-step swap ends, or the process does, when the note has no name.
    #[test]
    fn a_note_caught_without_its_name_is_put_back() {
        for killed in [false, true] {
            let dir = Dir::new();
            fs::write(dir.note(), "as read").unwrap();
            let mut writer = dir.writer();
            writer.swap = Box::new(move |note, other| {
                move_new(note, &twin(other)).unwrap();
                assert!(!killed, "killed");
                Err(ErrorKind::PermissionDenied.into())
            });
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                replace(&mut writer, &dir.note()).is_err()
            }));
            assert_eq!(result.is_err(), killed);
            let mut told = writer.notices();
            std::mem::forget(writer);
            let mut next = dir.writer();
            if killed {
                assert!(!dir.note().exists());
                next.adopt_own(0);
                told = next.settle(KEEP_DISPLACED_MS, |_| Some(()));
            }
            assert_eq!(fs::read_to_string(dir.note()).unwrap(), "as read");
            assert!(told.len() == 1 && told[0].starts_with("Note.md: "), "{told:?}");
            let left: Vec<_> = fs::read_dir(data_dir(&dir)).unwrap().flatten().map(|e| e.file_name()).collect();
            assert!(left.iter().all(|name| !name.as_encoded_bytes().starts_with(b".")), "{left:?}");
        }
    }

    const PLAN: &str = "# Plan\n\nOld paragraph.\n\nToday's paragraph, see [x](#zn-cite:v1:smith).\n";
    const NEW_PLAN: &str =
        "# Plan\n\nOld paragraph.\n\nToday's paragraph, see [(Smith, 2020)](#zn-cite:427161:v1:smith).\n";

    fn replace_plan(writer: &mut NoteWriter, note: &Path) -> io::Result<Replaced> {
        let plan = Change {
            expected: PLAN.as_bytes(),
            new: NEW_PLAN.as_bytes(),
            ..change(note)
        };
        loop {
            match writer.replace(&plan, || Some(())) {
                // A virus scanner has the new file open.
                Ok(Replaced::InUse) => std::thread::sleep(Duration::from_millis(1)),
                replaced => return replaced,
            }
        }
    }

    /// [`swap_in_two_steps`] with something done while the note has no name.
    fn swap_with_gap(note: &Path, other: &Path, in_gap: impl FnOnce()) -> io::Result<PathBuf> {
        let old = twin(other);
        move_new(note, &old)?;
        in_gap();
        match move_new(other, note) {
            Ok(()) => Ok(old),
            Err(err) => {
                let _ = move_new(&old, note);
                Err(err)
            }
        }
    }

    fn append(note: &Path, line: &str) {
        let mut file = OpenOptions::new().append(true).create(true).open(note).unwrap();
        file.write_all(line.as_bytes()).unwrap();
    }

    /// What is in the originals under a name that Zinc never deletes.
    fn unsaved_texts(dir: &Dir) -> Vec<String> {
        let data = data_dir(dir);
        let unsaved = copies_in(&data).filter(|(path, _)| is_unsaved(path));
        unsaved.map(|(path, _)| fs::read_to_string(path).unwrap()).collect()
    }

    const OTHER_TEXTS: [&str; 3] = [
        // `echo - quick line >> Note.md`
        "- quick line\n",
        // A sync service puts yesterday's version there.
        "# Plan\n\nOld paragraph.\n",
        "Something else\n",
    ];

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Stop {
        No,
        InTheGap,
        AfterTheSwap,
    }

    #[test]
    fn a_file_made_while_the_note_has_no_name_stays_and_so_does_the_text_from_before() {
        for text in OTHER_TEXTS {
            for stop in [Stop::No, Stop::InTheGap, Stop::AfterTheSwap] {
                let dir = Dir::new();
                fs::write(dir.note(), PLAN).unwrap();
                let mut writer = dir.writer();
                writer.swap = Box::new(move |note, other| {
                    swap_with_gap(note, other, || {
                        append(note, text);
                        assert!(stop != Stop::InTheGap, "killed");
                    })
                });
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    replace_plan(&mut writer, &dir.note())
                }));
                if stop != Stop::InTheGap {
                    assert!(matches!(result.unwrap(), Ok(Replaced::Changed)));
                }
                if stop != Stop::No {
                    std::mem::forget(std::mem::replace(&mut writer, dir.writer()));
                    writer.adopt_own(0);
                }
                let told = writer.settle(KEEP_DISPLACED_MS, |_| Some(()));
                assert_eq!(fs::read_to_string(dir.note()).unwrap(), text, "{stop:?}");
                assert_eq!(unsaved_texts(&dir), [PLAN], "{stop:?}: {text}");
                let kept = copies_in(&data_dir(&dir)).next().unwrap().0;
                assert!(
                    told.len() == 1 && told[0].starts_with("Note.md: ") && told[0].contains(&*file_name(&kept)),
                    "{stop:?}: {told:?}"
                );
                assert!(left_behind_in(&data_dir(&dir)).is_empty());
                assert_eq!(fs::read_dir(data_dir(&dir)).unwrap().count(), 1, "{stop:?}");
            }
        }
    }

    #[test]
    fn a_file_put_in_the_place_of_the_new_version_costs_no_text() {
        for (_, swap) in SWAPS {
            for text in OTHER_TEXTS {
                for stop in [Stop::No, Stop::AfterTheSwap] {
                    let dir = Dir::new();
                    fs::write(dir.note(), PLAN).unwrap();
                    let mut writer = dir.writer();
                    writer.swap = Box::new(swap);
                    assert!(matches!(replace_plan(&mut writer, &dir.note()), Ok(Replaced::Done(_))));
                    fs::write(dir.0.join("sync"), text).unwrap();
                    fs::rename(dir.0.join("sync"), dir.note()).unwrap();
                    if stop != Stop::No {
                        std::mem::forget(std::mem::replace(&mut writer, dir.writer()));
                        writer.adopt_own(0);
                    }
                    assert_eq!(writer.settle(KEEP_DISPLACED_MS, |_| Some(())).len(), 1, "{text}");
                    assert_eq!(fs::read_to_string(dir.note()).unwrap(), text);
                    assert_eq!(unsaved_texts(&dir), [PLAN]);
                }
            }
        }
    }

    #[test]
    fn a_note_that_was_removed_or_changed_once_more_is_checked_too() {
        let dir = Dir::new();
        fs::write(dir.note(), PLAN).unwrap();
        let mut writer = dir.writer();
        replace_plan(&mut writer, &dir.note()).unwrap();
        fs::remove_file(dir.note()).unwrap();
        assert_eq!(writer.settle(KEEP_DISPLACED_MS, |_| Some(())).len(), 1);
        assert_eq!(unsaved_texts(&dir), [PLAN]);

        // Another program's file is itself changed by Zinc before the first check is due.
        let dir = Dir::new();
        fs::write(dir.note(), PLAN).unwrap();
        let mut writer = dir.writer();
        replace_plan(&mut writer, &dir.note()).unwrap();
        fs::remove_file(dir.note()).unwrap();
        fs::write(dir.note(), "as read").unwrap();
        assert!(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::Done(_))));
        assert_eq!(writer.settle(KEEP_DISPLACED_MS, |_| Some(())).len(), 1);
        assert_eq!(unsaved_texts(&dir), [PLAN]);
    }

    /// What people do with a note right after Zinc updated it is no reason for a message.
    #[test]
    fn ordinary_edits_after_an_update_are_not_reported() {
        let typed = NEW_PLAN.replace("paragraph, see", "text, look at").replace("Old paragraph.\n\n", "");
        let longer = NEW_PLAN.replace("smith).", "smith), and more.");
        let undone = format!("{PLAN}More.\n");
        for (text, by_renaming) in [
            (NEW_PLAN, true),
            (&typed, false),
            (&longer, false),
            (&longer, true),
            (&undone, false),
            (&undone, true),
        ] {
            for restart in [false, true] {
                let dir = Dir::new();
                fs::write(dir.note(), PLAN).unwrap();
                let mut writer = dir.writer();
                replace_plan(&mut writer, &dir.note()).unwrap();
                if by_renaming {
                    fs::write(dir.0.join("saved"), text).unwrap();
                    fs::rename(dir.0.join("saved"), dir.note()).unwrap();
                } else {
                    fs::write(dir.note(), text).unwrap();
                }
                if restart {
                    std::mem::forget(std::mem::replace(&mut writer, dir.writer()));
                    writer.adopt_own(0);
                }
                assert_eq!(writer.settle(KEEP_DISPLACED_MS, |_| Some(())), [""; 0], "{text}");
                assert_eq!(fs::read_to_string(dir.note()).unwrap(), text);
                assert_eq!(dir.originals(), [PLAN]);
                assert!(unsaved_texts(&dir).is_empty());
            }
        }
    }

    /// Zinc changes one note twice before it looks back at the first change.
    #[test]
    fn two_updates_in_a_row_are_not_reported() {
        for restart in [false, true] {
            let dir = Dir::new();
            fs::write(dir.note(), PLAN).unwrap();
            let mut writer = dir.writer();
            replace_plan(&mut writer, &dir.note()).unwrap();
            let next = NEW_PLAN.replace("(Smith, 2020)", "\\[1\\]").replace("427161", "202788");
            let note = dir.note();
            let again = Change {
                expected: NEW_PLAN.as_bytes(),
                new: next.as_bytes(),
                ..change(&note)
            };
            assert!(matches!(writer.replace(&again, || Some(())), Ok(Replaced::Done(_))));
            if restart {
                std::mem::forget(std::mem::replace(&mut writer, dir.writer()));
                writer.adopt_own(0);
            }
            assert_eq!(writer.settle(KEEP_DISPLACED_MS, |_| Some(())), [""; 0]);
            assert!(unsaved_texts(&dir).is_empty());
        }
    }

    #[test]
    fn an_original_is_not_cleaned_up_before_its_note_was_read_back() {
        let dir = Dir::new();
        fs::write(dir.note(), PLAN).unwrap();
        let mut writer = dir.writer();
        replace_plan(&mut writer, &dir.note()).unwrap();
        for (path, _) in copies_in(&data_dir(&dir)) {
            let old = SystemTime::now() - 2 * KEEP_ORIGINALS;
            File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
        }
        prune(&data_dir(&dir), KEEP_ORIGINALS, 0);
        writer.tidy(1);
        assert_eq!(dir.originals(), [PLAN]);
        writer.settle(KEEP_DISPLACED_MS, |_| Some(()));
        writer.tidy(2);
        assert!(dir.originals().is_empty());
    }

    /// Another program appends a line, making the file when it is not there, at another moment of
    /// the swap in each round or, with `in_gap`, always while the note has no name.
    fn append_at_the_swap(swap: fn(&Path, &Path) -> io::Result<PathBuf>, in_gap: bool, rounds: u64) {
        let dir = Dir::new();
        let note = dir.note();
        let mut writer = dir.writer();
        let mut new_files = 0;
        for round in 0..rounds {
            let _ = fs::remove_file(&note);
            fs::write(&note, PLAN).unwrap();
            let _ = fs::remove_dir_all(data_dir(&dir));
            let line = format!("- quick line {round}\n");
            let (send, appended) = std::sync::mpsc::channel();
            let turn = std::sync::Mutex::new(Some((send, line.clone())));
            writer.swap = Box::new(move |note, other| {
                let Some((send, line)) = turn.lock().unwrap().take() else {
                    return swap(note, other);
                };
                if in_gap {
                    return swap_with_gap(note, other, || append(note, &line));
                }
                let path = note.to_path_buf();
                let delay = Duration::from_nanos((round * 7919) % 120_000);
                let thread = std::thread::spawn(move || {
                    let started = std::time::Instant::now();
                    while started.elapsed() < delay {}
                    append(&path, &line);
                });
                send.send(thread).unwrap();
                swap(note, other)
            });
            replace_plan(&mut writer, &note).unwrap();
            for thread in appended.try_iter() {
                thread.join().unwrap();
            }
            let mut told = Vec::new();
            for n in 1.. {
                told.extend(writer.settle(n * KEEP_DISPLACED_MS, |_| Some(())));
                if writer.displaced.is_empty() {
                    break;
                }
            }
            let now = fs::read_to_string(&note).unwrap();
            let kept = unsaved_texts(&dir);
            for part in ["Old paragraph.", "Today's paragraph", line.trim_end()] {
                if !now.contains(part) {
                    assert!(kept.iter().any(|text| text.contains(part)), "round {round}: lost {part}");
                    assert!(!told.is_empty(), "round {round}: the user was not told");
                }
            }
            new_files += u64::from(now == line);
            assert_eq!(dir.vault_files(), 1, "round {round}");
        }
        println!("APPEND in gap {in_gap}: nothing lost in {rounds} rounds, {new_files} times a new file");
        assert!(!in_gap || new_files == rounds);
    }

    fn append_at_every_swap(rounds: u64) {
        std::thread::scope(|scope| {
            for part in 0..8 {
                let (_, swap) = SWAPS[part % 2];
                scope.spawn(move || append_at_the_swap(swap, part < 4, rounds / 4));
            }
        });
    }

    #[test]
    fn no_appended_line_and_no_note_is_lost() {
        append_at_every_swap(40);
    }

    #[test]
    #[ignore = "takes minutes"]
    fn no_appended_line_and_no_note_is_lost_in_four_thousand_rounds() {
        append_at_every_swap(4_000);
    }

    #[test]
    fn a_note_that_cannot_be_put_back_keeps_both_texts() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut writer = dir.writer();
        let vault = dir.0.join("vault");
        let away = dir.0.join("away");
        writer.swap = Box::new({
            let (vault, away) = (vault.clone(), away.clone());
            move |note, other| {
                move_new(note, &twin(other)).unwrap();
                // The folder is not there for the way back.
                fs::rename(&vault, &away).unwrap();
                Err(ErrorKind::PermissionDenied.into())
            }
        });
        assert!(replace(&mut writer, &dir.note()).is_err());
        assert!(writer.notices()[0].contains("cannot put it back"), "{:?}", writer.notices());
        let mut left: Vec<_> = left_behind_in(&data_dir(&dir))
            .iter()
            .map(|file| fs::read_to_string(file).unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["as read", "new"]);
        assert_eq!(dir.originals(), ["as read"]);
        drop(writer);
        fs::rename(&away, &vault).unwrap();
        let mut next = dir.writer();
        next.adopt_own(0);
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "as read");
    }

    #[test]
    fn what_an_unfinished_change_of_zinc_leaves_is_nobodys_text() {
        for stage in ["half written", "ready", "swapped", "swapped back"] {
            let dir = Dir::new();
            fs::write(dir.note(), "as read").unwrap();
            let data = data_dir(&dir);
            make_private_dir(&data).unwrap();
            let name = |old: &str, new: &str| {
                let hash = |text: &str| fnv1a_hash(text.as_bytes());
                data.join(format!("{DISPLACED_PREFIX}{:016x}-{:016x}-1-1", hash(old), hash(new)))
            };
            let temp = name("as read", "new");
            if stage == "half written" {
                fs::write(data.join(format!("{UNFINISHED_PREFIX}1-1")), "ne").unwrap();
            } else {
                let note = dir.note();
                prepare(&temp, &change(&note), &note, &data.join("Note.md")).unwrap();
            }
            let swaps = match stage {
                "swapped" => 1,
                "swapped back" => 2,
                _ => 0,
            };
            let mut other = temp;
            for _ in 0..swaps {
                other = swap_files(&dir.note(), &other).unwrap();
            }
            let before = fs::read_to_string(dir.note()).unwrap();
            let mut next = dir.writer();
            next.adopt_own(0);
            assert_eq!(next.settle(KEEP_DISPLACED_MS, |_| Some(())), [""; 0], "{stage}");
            assert!(next.notices().is_empty() && dir.originals().is_empty(), "{stage}");
            assert_eq!(fs::read_to_string(dir.note()).unwrap(), before);
        }
    }

    /// Zinc can be killed at any moment, so a file it needs at the next start is never emptied first.
    #[test]
    fn what_the_next_run_reads_is_replaced_in_one_step() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut writer = dir.writer();
        assert!(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::Done(_))));
        let record = note_name_file(&left_behind_in(&data_dir(&dir))[0]);
        let whole = fs::read_to_string(&record).unwrap();
        // Still the file from before the second change, whatever has its name by then.
        let mut before = File::open(&record).unwrap();
        let note = dir.note();
        let again = Change { expected: b"new", new: b"newer", ..change(&note) };
        assert!(matches!(writer.replace(&again, || Some(())), Ok(Replaced::Done(_))));
        assert_ne!(fs::read_to_string(&record).unwrap(), whole, "the check was not written down");
        let mut seen = String::new();
        before.read_to_string(&mut seen).unwrap();
        assert_eq!(seen, whole);
    }

    #[test]
    fn nobody_is_blamed_when_the_note_is_not_known() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut writer = dir.writer();
        assert!(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::Done(_))));
        fs::write(note_name_file(&left_behind_in(&data_dir(&dir))[0]), "").unwrap();
        std::mem::forget(writer);
        let mut next = dir.writer();
        next.adopt_own(0);
        let told = next.settle(KEEP_DISPLACED_MS, |_| Some(()));
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("cannot tell which one"), "{told:?}");
        assert!(!told[0].contains("another program"), "{told:?}");
        assert_eq!(dir.originals(), ["as read", "as read"]);
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "new");
    }

    /// Runs only as the child of the next test.
    #[test]
    fn replace_until_killed() {
        let Some(root) = std::env::var_os("ZN_NOTE_WRITE_CHILD").map(PathBuf::from) else {
            return;
        };
        let mut writer = NoteWriter::new(root.join("originals"));
        for n in 0.. {
            let note = root.join(format!("vault/{}.md", n % 20));
            let expected = fs::read(&note).unwrap();
            let new = [expected.as_slice(), b"+"].concat();
            let change = Change { expected: &expected, new: &new, ..change(&note) };
            writer.replace(&change, || Some(())).unwrap();
            if n % 40 == 39 {
                writer.settle(u64::MAX, |_| Some(()));
            }
        }
    }

    #[test]
    fn a_killed_zinc_leaves_whole_notes_and_blames_nobody() {
        for round in 0..40_u64 {
            let dir = Dir::new();
            for n in 0..20 {
                fs::write(dir.0.join(format!("vault/{n}.md")), format!("note {n} ")).unwrap();
            }
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "note_write::tests::replace_until_killed"])
                .env("ZN_NOTE_WRITE_CHILD", &dir.0)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            while !data_dir(&dir).exists() {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_micros(500 + round * 1_370));
            child.kill().unwrap();
            child.wait().unwrap();
            let mut next = dir.writer();
            next.adopt_own(0);
            let told = next.settle(KEEP_DISPLACED_MS, |_| Some(()));
            assert!(told.iter().all(|told| told.contains("put it back")), "round {round}: {told:?}");
            for n in 0..20 {
                let text = fs::read_to_string(dir.0.join(format!("vault/{n}.md"))).unwrap();
                let rest = text.strip_prefix(&format!("note {n} ")).expect("damaged");
                assert!(rest.bytes().all(|b| b == b'+'), "{text}");
            }
            assert_eq!(dir.vault_files(), 20);
            let left = left_behind_in(&data_dir(&dir));
            // Unfinished files, which a later start deletes once they are a day old.
            let only_unfinished = |file: &PathBuf| {
                file_name(file).starts_with(UNFINISHED_PREFIX)
                    || is_watch_temp(file.file_name().unwrap())
            };
            assert!(left.iter().all(only_unfinished), "round {round}: {left:?}");
        }
    }

    #[test]
    fn only_old_unfinished_copies_of_zinc_are_removed() {
        let dir = Dir::new();
        let mut writer = dir.writer();
        for (name, days, stays) in [
            (".zinc-watch-tmp-12-3", 2, false),
            (".zinc-watch-tmp-12-4", 0, true),
            (".zinc-watch-tmp-mine", 2, true),
        ] {
            let path = dir.0.join("vault").join(name);
            let time = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60 + 60);
            File::create(&path).unwrap().set_modified(time).unwrap();
            if is_left_behind(OsStr::new(name)) {
                writer.adopt(path.clone(), 0);
            }
            assert_eq!(path.exists(), stays, "{name}");
        }
    }

    #[test]
    fn a_hard_linked_note_is_not_written() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        fs::hard_link(dir.note(), dir.0.join("Second.md")).unwrap();
        let err = replace(&mut dir.writer(), &dir.note()).err().expect("refused");
        assert!(err.to_string().contains("hard links"), "{err}");
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "as read");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn extended_attributes_are_kept() {
        use rustix::fs::{XattrFlags, getxattr, setxattr};
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        setxattr(dir.note(), "user.tags", b"Important", XattrFlags::empty()).unwrap();
        assert!(matches!(replace(&mut dir.writer(), &dir.note()), Ok(Replaced::Done(_))));
        let mut value = [0_u8; 64];
        let len = getxattr(dir.note(), "user.tags", &mut value[..]).unwrap();
        assert_eq!(&value[..len], b"Important");
    }

    #[test]
    fn originals_are_limited_in_age_and_size() {
        let dir = Dir::new();
        let folder = dir.0.join("originals");
        fs::create_dir_all(&folder).unwrap();
        for (name, days) in [("new", 1), ("middle", 2), ("big", 3), ("old", 40)] {
            let file = File::create(folder.join(name)).unwrap();
            file.set_len(100).unwrap();
            let time = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
            file.set_modified(time).unwrap();
        }
        let left = || {
            let mut names: Vec<_> = fs::read_dir(&folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        prune(&folder, KEEP_ORIGINALS, 1_000);
        assert_eq!(left(), ["big", "middle", "new"]);
        prune(&folder, KEEP_ORIGINALS, 250);
        assert_eq!(left(), ["middle", "new"]);
    }

    #[test]
    fn text_that_is_in_no_note_is_never_deleted_and_stops_zinc_when_there_is_too_much() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        make_private_dir(&data_dir(&dir)).unwrap();
        let unsaved = write_copy(&data_dir(&dir), &dir.note(), b"only here", UNSAVED_MARK).unwrap();
        let file = File::options().write(true).open(&unsaved).unwrap();
        file.set_len(MAX_ORIGINALS_BYTES + 1).unwrap();
        file.set_modified(SystemTime::now() - 2 * KEEP_ORIGINALS).unwrap();
        let mut writer = dir.writer();
        writer.adopt_own(0);
        assert_eq!(writer.settle(0, |_| Some(())).len(), 1, "a restart tells the user again");
        writer.tidy(1);
        assert!(unsaved.exists() && writer.is_full());
        let why = writer.why_stopped().expect("it says why");
        assert!(why.contains("cited copies") && why.contains("originals"), "{why}");
        assert_eq!(writer.notices().len(), 1);
        let err = replace(&mut writer, &dir.note()).err().expect("refused");
        assert_eq!(err.kind(), ErrorKind::StorageFull);
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "as read");
        fs::remove_file(&unsaved).unwrap();
        assert!(!writer.is_full() && writer.why_stopped().is_none() && writer.notices().is_empty());
        assert!(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::Done(_))));
    }

    #[test]
    fn old_originals_go_once_a_day_without_any_change() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut writer = dir.writer();
        replace(&mut writer, &dir.note()).unwrap();
        writer.tidy(1);
        for (path, _) in copies_in(&data_dir(&dir)) {
            let old = SystemTime::now() - KEEP_ORIGINALS - Duration::from_secs(60);
            File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
        }
        writer.tidy(1);
        assert_eq!(dir.originals().len(), 1);
        writer.settle(KEEP_DISPLACED_MS, |_| Some(()));
        writer.tidy(2);
        assert!(dir.originals().is_empty());
    }
}
