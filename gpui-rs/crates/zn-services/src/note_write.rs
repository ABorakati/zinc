//! Replacing a file somebody else may be writing at the same moment, without losing their text.
//!
//! Comparing a file with what was read and then renaming a new one over it leaves a gap: a save
//! that lands in between, or later through a handle that was already open, goes into a file that
//! has no name any more. So [`NoteWriter::replace`] swaps the two files in one step instead. The
//! old file stays next to the note, hidden, for [`KEEP_DISPLACED_MS`], and is compared with what
//! was read right after the swap and again before it is deleted. A difference is somebody's text:
//! the old file is swapped back, or kept with the originals when the note has changed again too.
//!
//! The text from before every change is also saved outside the note's folder ([`Originals`]).

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Error, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::doc_watch_service::{fnv1a_hash, metadata_stamp};

/// How long the replaced file is kept, to catch a program that still writes into it.
pub(crate) const KEEP_DISPLACED_MS: u64 = 10_000;

/// How long, and up to how much in total, the originals of changed notes are kept.
const KEEP_ORIGINALS: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_ORIGINALS_BYTES: u64 = 200 * 1024 * 1024;
/// Old originals are looked for again after this much was added.
const PRUNE_EVERY_BYTES: u64 = 8 * 1024 * 1024;

/// Replaced files start with this and the hash of what they held when Zinc read them, so one left
/// behind by a crash can still be checked.
const DISPLACED_PREFIX: &str = ".zinc-old-";

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) enum Replaced {
    /// The file is new, and has this `(mtime_nanos, byte_len)`.
    Done((u128, u64)),
    /// Somebody else changed the file since it was read. It holds their text.
    Changed,
    /// Watching stopped meanwhile. The file is as it was.
    NotAllowed,
}

/// Text another program wrote too late to keep it in the note.
pub(crate) struct LateText {
    /// The watched folder or document the note belongs to.
    pub(crate) owner: PathBuf,
    pub(crate) message: String,
}

struct Displaced {
    owner: PathBuf,
    /// The note it was replaced in; `None` for one that an earlier run left behind.
    note: Option<PathBuf>,
    file: PathBuf,
    /// Hashes of the note before and after the change.
    old: u64,
    new: u64,
    since_ms: u64,
}

type Swap = Box<dyn Fn(&Path, &Path) -> io::Result<PathBuf> + Send>;

pub(crate) struct NoteWriter {
    originals: Originals,
    displaced: Vec<Displaced>,
    /// [`swap_files`], replaced by tests that write at the worst moment.
    pub(crate) swap: Swap,
}

impl NoteWriter {
    pub(crate) fn new(originals: PathBuf) -> Self {
        Self {
            originals: Originals {
                dir: originals,
                unpruned: PRUNE_EVERY_BYTES,
            },
            displaced: Vec::new(),
            swap: Box::new(swap_files),
        }
    }

    /// Replace `note`, which the caller read as `expected`, by `new`, keeping its permissions,
    /// owner, tags and other attributes. `permit` is asked last and held while the note changes.
    pub(crate) fn replace<P>(
        &mut self,
        owner: &Path,
        note: &Path,
        expected: &[u8],
        new: &[u8],
        now_ms: u64,
        permit: impl FnOnce() -> Option<P>,
    ) -> io::Result<Replaced> {
        // Swapping a symbolic link would leave its target stale.
        let note = fs::canonicalize(note)?;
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
        if fs::read(&note)? != expected {
            return Ok(Replaced::Changed);
        }
        let old = fnv1a_hash(expected);
        let original = self
            .originals
            .save(&note, expected, "")
            .map_err(|err| Error::other(format!("the original cannot be kept: {err}")))?;
        let temp = note.with_file_name(format!(
            "{DISPLACED_PREFIX}{old:016x}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let replaced = write_like(&temp, new, &source, &meta).and_then(|stamp| {
            drop(source);
            let Some(_permit) = permit() else {
                return Ok(Replaced::NotAllowed);
            };
            if fs::read(&note)? != expected {
                return Ok(Replaced::Changed);
            }
            let displaced = (self.swap)(&note, &temp)?;
            let is_as_read = fs::read(&displaced).is_ok_and(|text| text == expected);
            if !is_as_read && self.put_back(&note, &displaced, fnv1a_hash(new)).is_ok() {
                return Ok(Replaced::Changed);
            }
            // Also when it could not be put back: the text is safe in there, and `settle` tries again.
            self.displaced.push(Displaced {
                owner: owner.to_path_buf(),
                note: Some(note.clone()),
                file: displaced,
                old,
                new: fnv1a_hash(new),
                since_ms: now_ms,
            });
            Ok(Replaced::Done(stamp))
        });
        if !matches!(replaced, Ok(Replaced::Done(_))) {
            // Before the swap this is Zinc's own text; after a swap it has another purpose or is gone.
            if fs::read(&temp).is_ok_and(|text| text == new) {
                remove(&temp);
            }
            remove(&original);
        }
        replaced
    }

    /// Swap `displaced` back into `note`, whose text Zinc wrote and has the hash `new`.
    fn put_back(&self, note: &Path, displaced: &Path, new: u64) -> io::Result<()> {
        let ours = (self.swap)(note, displaced)?;
        match fs::read(&ours) {
            Ok(text) if fnv1a_hash(&text) == new => remove(&ours),
            // Somebody wrote into Zinc's version in the meantime: that text counts as well.
            Ok(_) => self.keep_late_text(note, &ours).map(|_| ())?,
            Err(err) => return Err(err),
        }
        Ok(())
    }

    /// Move text that has no place in the note any more to the originals.
    fn keep_late_text(&self, note: &Path, file: &Path) -> io::Result<PathBuf> {
        let kept = self.originals.write(note, &fs::read(file)?, " unsaved")?;
        remove(file);
        Ok(kept)
    }

    /// Check a file an earlier run left behind in `owner`.
    pub(crate) fn adopt(&mut self, owner: &Path, file: PathBuf, now_ms: u64) {
        let known = self.displaced.iter().any(|d| d.file == file);
        let hash = file
            .file_name()
            .and_then(|name| name.to_str()?.strip_prefix(DISPLACED_PREFIX)?.get(..16))
            .and_then(|hash| u64::from_str_radix(hash, 16).ok());
        if let Some(old) = hash
            && !known
        {
            self.displaced.push(Displaced {
                owner: owner.to_path_buf(),
                note: None,
                file,
                old,
                new: 0,
                since_ms: now_ms,
            });
        }
    }

    /// When [`NoteWriter::settle`] has something to do next.
    pub(crate) fn next_ms(&self) -> Option<u64> {
        let since = self.displaced.iter().map(|d| d.since_ms).min()?;
        Some(since + KEEP_DISPLACED_MS)
    }

    /// Delete the replaced files that are old enough, unless somebody wrote into them. `permit`
    /// says whether a note of that folder or document may still be changed.
    pub(crate) fn settle<P>(
        &mut self,
        now_ms: u64,
        permit: impl Fn(&Path) -> Option<P>,
    ) -> Vec<LateText> {
        let (ripe, waiting) = std::mem::take(&mut self.displaced)
            .into_iter()
            .partition(|d| now_ms.saturating_sub(d.since_ms) >= KEEP_DISPLACED_MS);
        self.displaced = waiting;
        ripe.into_iter()
            .filter_map(|d: Displaced| {
                let message = self.settle_one(&d, permit(&d.owner))?;
                log::warn!("cite watch: {}: {message}", d.owner.display());
                Some(LateText {
                    owner: d.owner,
                    message,
                })
            })
            .collect()
    }

    fn settle_one<P>(&self, displaced: &Displaced, permit: Option<P>) -> Option<String> {
        let file = &displaced.file;
        match fs::read(file) {
            Ok(text) if fnv1a_hash(&text) == displaced.old => {
                remove(file);
                return None;
            }
            Err(err) if err.kind() == ErrorKind::NotFound => return None,
            _ => {}
        }
        let note = displaced.note.as_deref();
        // The note still holds what Zinc wrote, so the late text can simply take its place.
        if let Some(note) = note
            && permit.is_some()
            && fs::read(note).is_ok_and(|text| fnv1a_hash(&text) == displaced.new)
            && self.put_back(note, file, displaced.new).is_ok()
        {
            return None;
        }
        let name = note.unwrap_or(file).file_name().unwrap_or_default();
        let name = name.to_string_lossy();
        Some(match self.keep_late_text(note.unwrap_or(file), file) {
            Ok(kept) => format!(
                "{name}: another program saved while Zinc updated it. That text is in {}",
                kept.display()
            ),
            Err(err) => format!(
                "{name}: another program saved while Zinc updated it. That text is in {} ({err})",
                file.display()
            ),
        })
    }
}

impl Drop for NoteWriter {
    /// Closing Zinc does not wait for the last check. What it does not get to is checked by the
    /// next run ([`NoteWriter::adopt`]).
    fn drop(&mut self) {
        if self.displaced.is_empty() {
            return;
        }
        let originals = std::mem::take(&mut self.originals.dir);
        let displaced = std::mem::take(&mut self.displaced);
        let checked = std::thread::Builder::new()
            .name("zn-cite-tidy".to_owned())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(KEEP_DISPLACED_MS));
                let mut last = Self::new(originals);
                last.displaced = displaced;
                // Nothing may be watched any more, so no note is changed.
                last.settle(u64::MAX, |_| None::<()>);
            });
        if let Err(err) = checked {
            log::warn!("cite watch: replaced files stay until the next start: {err}");
        }
    }
}

/// Whether `name` is a replaced file waiting for its last check.
pub(crate) fn is_displaced_name(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes()
        .starts_with(DISPLACED_PREFIX.as_bytes())
}

/// Files an earlier run left behind directly in `folder`.
pub(crate) fn displaced_in(folder: &Path) -> Vec<PathBuf> {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| is_displaced_name(&entry.file_name()))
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

// -----------------------------------------------------------------------------
// Originals
// -----------------------------------------------------------------------------

/// Copies of notes from before Zinc changed them, in Zinc's own data folder.
struct Originals {
    dir: PathBuf,
    /// Bytes added since old copies were last removed.
    unpruned: u64,
}

impl Originals {
    fn save(&mut self, note: &Path, text: &[u8], mark: &str) -> io::Result<PathBuf> {
        self.unpruned += text.len() as u64;
        if self.unpruned >= PRUNE_EVERY_BYTES {
            self.unpruned = 0;
            prune(&self.dir, KEEP_ORIGINALS, MAX_ORIGINALS_BYTES);
        }
        self.write(note, text, mark)
    }

    /// `Paper (2026-12-22T19-04-05.123Z 1a2b3c4d-7).md`: when, which folder, and a counter.
    fn write(&self, note: &Path, text: &[u8], mark: &str) -> io::Result<PathBuf> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.dir)?;
        let stem = note.file_stem().unwrap_or_default().to_string_lossy();
        let stem: String = stem.chars().take(60).collect();
        let now = zn_ops::maintenance::format_iso_utc(zn_ops::maintenance::now_ms());
        let folder = fnv1a_hash(note.as_os_str().as_encoded_bytes()) as u32;
        let extension = note
            .extension()
            .map_or_else(String::new, |ext| format!(".{}", ext.to_string_lossy()));
        let path = self.dir.join(format!(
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
}

/// Remove copies older than `max_age`, then the oldest ones until `max_bytes` are left.
fn prune(dir: &Path, max_age: Duration, max_bytes: u64) {
    let mut copies: Vec<(SystemTime, u64, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok().filter(Metadata::is_file)?;
            Some((meta.modified().ok()?, meta.len(), entry.path()))
        })
        .collect();
    copies.sort_unstable_by(|a, b| b.cmp(a));
    let now = SystemTime::now();
    let mut total = 0;
    for (modified, len, path) in copies {
        total += len;
        let age = now.duration_since(modified).unwrap_or_default();
        if age > max_age || total > max_bytes {
            remove(&path);
        }
    }
}

fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Write and sync a new file with the owner, permissions and attributes of `source`; returns its
/// `(mtime_nanos, byte_len)`.
fn write_like(
    path: &Path,
    text: &[u8],
    source: &File,
    meta: &Metadata,
) -> io::Result<(u128, u64)> {
    let mut file = create_private(path)?;
    let written = file
        .write_all(text)
        .and_then(|()| copy_attributes(source, meta, &file))
        .and_then(|()| file.sync_all())
        .and_then(|()| Ok(metadata_stamp(&file.metadata()?)));
    if written.is_err() {
        remove(path);
    }
    written
}

// -----------------------------------------------------------------------------
// Per platform
// -----------------------------------------------------------------------------

#[cfg(unix)]
fn link_count(_file: &File, meta: &Metadata) -> io::Result<u64> {
    Ok(std::os::unix::fs::MetadataExt::nlink(meta))
}

/// Swap two files of one folder in one step. Returns where the one that was at `note` is now.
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
fn copy_attributes(source: &File, meta: &Metadata, target: &File) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, fchown};
    let own = target.metadata()?;
    if (own.uid(), own.gid()) != (meta.uid(), meta.gid()) {
        fchown(target, Some(meta.uid()), Some(meta.gid())).map_err(|err| {
            Error::new(err.kind(), "the file belongs to another user or group")
        })?;
    }
    target.set_permissions(meta.permissions())?;
    copy_extended(source, meta, target);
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

#[cfg(windows)]
fn link_count(file: &File, _meta: &Metadata) -> io::Result<u64> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open for as long as `file` lives, and `info` is a valid place to write.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(Error::last_os_error());
    }
    Ok(u64::from(info.nNumberOfLinks))
}

/// Put `other` in the place of `note`. Windows gives it the attributes, access list, streams and
/// creation time of `note`. Returns where the old file is now.
#[cfg(windows)]
fn swap_files(note: &Path, other: &Path) -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
    let mut old = other.as_os_str().to_owned();
    old.push("-b");
    let old = PathBuf::from(old);
    let wide = |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain([0]).collect() };
    let (note_w, other_w, old_w) = (wide(note), wide(other), wide(&old));
    // SAFETY: the three names end in a zero and outlive the call; the last two must be null.
    let done = unsafe {
        ReplaceFileW(
            note_w.as_ptr(),
            other_w.as_ptr(),
            old_w.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if done != 0 {
        return Ok(old);
    }
    let err = Error::last_os_error();
    // It can fail half-way, with the note already moved: give it its name back.
    if !note.exists() && old.exists() {
        fs::rename(&old, note)?;
    }
    Err(err)
}

// `swap_files` copies the attributes.
#[cfg(windows)]
fn copy_attributes(_source: &File, _meta: &Metadata, _target: &File) -> io::Result<()> {
    Ok(())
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
            let mut texts: Vec<String> = fs::read_dir(self.0.join("originals"))
                .into_iter()
                .flatten()
                .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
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

    fn replace(writer: &mut NoteWriter, note: &Path) -> io::Result<Replaced> {
        writer.replace(note, note, b"as read", b"new", 0, || Some(()))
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

    #[test]
    fn a_late_write_through_an_open_handle_returns_to_the_note() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut open = OpenOptions::new().append(true).open(dir.note()).unwrap();
        let mut writer = dir.writer();
        assert!(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::Done(_))));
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
            let mut open = OpenOptions::new().append(true).open(dir.note()).unwrap();
            let mut writer = dir.writer();
            assert!(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::Done(_))));
            open.write_all(b" late").unwrap();
            if watched {
                fs::write(dir.note(), "newer").unwrap();
            }
            let late = writer.settle(KEEP_DISPLACED_MS, |_| watched.then_some(()));
            assert_eq!(late.len(), 1);
            assert!(late[0].message.contains("originals"), "{}", late[0].message);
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
            let [left] = &displaced_in(&dir.0.join("vault"))[..] else {
                panic!("one file is left");
            };
            OpenOptions::new().append(true).open(left).unwrap().write_all(late.as_bytes()).unwrap();
            let mut next = dir.writer();
            next.adopt(&dir.0, left.clone(), 0);
            next.adopt(&dir.0, left.clone(), 0);
            assert_eq!(next.settle(KEEP_DISPLACED_MS, |_| Some(())).len(), usize::from(!late.is_empty()));
            assert_eq!(dir.vault_files(), 1);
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
        let stopped = writer.replace(&dir.0, &dir.note(), b"as read", b"new", 0, || None::<()>);
        assert!(matches!(stopped, Ok(Replaced::NotAllowed)));
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "as read");
        assert_eq!(dir.vault_files(), 1);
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
}
