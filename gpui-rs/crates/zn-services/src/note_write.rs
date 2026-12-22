//! Replacing a file somebody else may be writing at the same moment, without losing their text.
//!
//! Comparing a file with what was read and then renaming a new one over it leaves a gap: a save
//! that lands in between, or later through a handle that was already open, goes into a file that
//! has no name any more. So [`NoteWriter::replace`] swaps the two files in one step instead. The
//! old file is kept for [`KEEP_DISPLACED_MS`], in Zinc's data folder or, when that is on another
//! drive, hidden next to the note. It is compared with what was read right after the swap and again
//! before it is deleted. A difference is somebody's text: the old file is swapped back, or kept with
//! the originals when the note has changed again too.
//!
//! A program that keeps the file open for longer would go on writing into the old one. So nothing is
//! replaced while another program has it open for writing, and an old file that is still open is kept
//! until it is closed.
//!
//! The text from before every change is also saved outside the note's folder ([`Originals`]).

use std::ffi::OsStr;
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

/// An unfinished copy older than this was left by a crash.
const OLD_TEMP: Duration = Duration::from_secs(24 * 60 * 60);

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// One file to replace.
pub(crate) struct Change<'a> {
    /// The watched folder or document it belongs to.
    pub(crate) owner: &'a Path,
    pub(crate) note: &'a Path,
    /// What the caller read.
    pub(crate) expected: &'a [u8],
    pub(crate) new: &'a [u8],
    pub(crate) now_ms: u64,
}

pub(crate) enum Replaced {
    /// The file is new, and has this `(mtime_nanos, byte_len)`.
    Done((u128, u64)),
    /// Somebody else changed the file since it was read. It holds their text.
    Changed,
    /// Another program has the file open for writing. The file is as it was.
    InUse,
    /// Watching stopped meanwhile. The file is as it was.
    NotAllowed,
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
            displaced: Vec::new(),
            originals: Originals {
                dir: originals,
                unpruned: PRUNE_EVERY_BYTES,
            },
            swap: Box::new(swap_files),
        }
    }

    /// Make `change`, keeping the note's permissions, owner, tags and other attributes. `permit` is
    /// asked last and held while the note changes.
    pub(crate) fn replace<P>(
        &mut self,
        change: &Change<'_>,
        permit: impl Fn() -> Option<P>,
    ) -> io::Result<Replaced> {
        let Change { expected, new, .. } = *change;
        // Swapping a symbolic link would leave its target stale.
        let note = fs::canonicalize(change.note)?;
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
        if is_open_elsewhere(&note) {
            return Ok(Replaced::InUse);
        }
        let old = fnv1a_hash(expected);
        let original = self
            .originals
            .save(&note, expected, "")
            .map_err(|err| Error::other(format!("the original cannot be kept: {err}")))?;
        let name = format!(
            "{DISPLACED_PREFIX}{old:016x}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        // Out of the note's folder if possible, where sync programs and Obsidian would see it.
        let mut temp = self.originals.dir.join(&name);
        let mut replaced = self.swap_in(change, &note, &temp, &source, &permit);
        if replaced
            .as_ref()
            .is_err_and(|err| err.kind() == ErrorKind::CrossesDevices)
        {
            remove(&temp);
            temp = note.with_file_name(&name);
            replaced = self.swap_in(change, &note, &temp, &source, &permit);
        }
        if !matches!(replaced, Ok(Replaced::Done(_))) {
            // Before the swap this is Zinc's own text; after a swap it has another purpose or is gone.
            if fs::read(&temp).is_ok_and(|text| text == new) {
                remove(&temp);
            }
            remove(&original);
        }
        replaced
    }

    /// Write `new` to `temp` and swap it with `note`. Fails with [`ErrorKind::CrossesDevices`],
    /// having changed nothing, when `temp` is on another drive.
    fn swap_in<P>(
        &mut self,
        change: &Change<'_>,
        note: &Path,
        temp: &Path,
        source: &File,
        permit: &impl Fn() -> Option<P>,
    ) -> io::Result<Replaced> {
        let Change { expected, new, .. } = *change;
        let stamp = write_like(temp, new, source)?;
        let Some(_permit) = permit() else {
            return Ok(Replaced::NotAllowed);
        };
        if fs::read(note)? != expected {
            return Ok(Replaced::Changed);
        }
        let displaced = (self.swap)(note, temp)?;
        let is_as_read = fs::read(&displaced).is_ok_and(|text| text == expected);
        if !is_as_read && self.put_back(note, &displaced, fnv1a_hash(new)).is_ok() {
            return Ok(Replaced::Changed);
        }
        // Also when it could not be put back: the text is safe in there, and `settle` tries again.
        self.displaced.push(Displaced {
            owner: change.owner.to_path_buf(),
            note: Some(note.to_path_buf()),
            file: displaced,
            old: fnv1a_hash(expected),
            new: fnv1a_hash(new),
            since_ms: change.now_ms,
        });
        Ok(Replaced::Done(stamp))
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

    /// Take care of what earlier runs left in Zinc's own folder.
    pub(crate) fn adopt_own(&mut self, now_ms: u64) {
        for file in left_behind_in(&self.originals.dir) {
            self.adopt(file, now_ms);
        }
    }

    /// Check a file an earlier run left behind, see [`is_left_behind`].
    pub(crate) fn adopt(&mut self, file: PathBuf, now_ms: u64) {
        if file.file_name().is_some_and(is_watch_temp) {
            remove_if_old(&file);
            return;
        }
        let known = self.displaced.iter().any(|d| d.file == file);
        let hash = file
            .file_name()
            .and_then(|name| name.to_str()?.strip_prefix(DISPLACED_PREFIX)?.get(..16))
            .and_then(|hash| u64::from_str_radix(hash, 16).ok());
        if let Some(old) = hash
            && !known
        {
            self.displaced.push(Displaced {
                owner: PathBuf::new(),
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
    /// says whether a note of that folder or document may still be changed. Returns what to tell the
    /// user about text that could not go back into its note.
    pub(crate) fn settle<P>(
        &mut self,
        now_ms: u64,
        permit: impl Fn(&Path) -> Option<P>,
    ) -> Vec<String> {
        let (ripe, waiting) = std::mem::take(&mut self.displaced)
            .into_iter()
            .partition(|d| now_ms.saturating_sub(d.since_ms) >= KEEP_DISPLACED_MS);
        self.displaced = waiting;
        ripe.into_iter()
            .filter_map(|mut d: Displaced| {
                let text = fs::read(&d.file);
                if text.is_ok_and(|text| fnv1a_hash(&text) == d.old) && is_open_elsewhere(&d.file) {
                    d.since_ms = now_ms;
                    self.displaced.push(d);
                    return None;
                }
                let message = self.settle_one(&d, permit(&d.owner))?;
                log::warn!("cite watch: {message}");
                Some(message)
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
        // An earlier run did not say which note its files belong to.
        let note = note.unwrap_or(Path::new("Unknown note"));
        let name = note.file_name().unwrap_or_default().to_string_lossy();
        Some(match self.keep_late_text(note, file) {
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
                // Files that are still open are left to the next run.
                last.displaced.clear();
            });
        if let Err(err) = checked {
            log::warn!("cite watch: replaced files stay until the next start: {err}");
        }
    }
}

/// Whether `name` is a file Zinc made beside a note and may have left there: a replaced file, or an
/// unfinished cited copy ([`crate::atomic_write_bytes`]).
pub(crate) fn is_left_behind(name: &OsStr) -> bool {
    name.as_encoded_bytes()
        .starts_with(DISPLACED_PREFIX.as_bytes())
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
pub(crate) fn left_behind_in(folder: &Path) -> Vec<PathBuf> {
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
            let is_copy = !is_left_behind(&entry.file_name());
            is_copy.then_some((meta.modified().ok()?, meta.len(), entry.path()))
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
fn write_like(path: &Path, text: &[u8], source: &File) -> io::Result<(u128, u64)> {
    let meta = source.metadata()?;
    let mut file = create_private(path)?;
    let written = same_drive(source, &meta, &file)
        .and_then(|()| file.write_all(text))
        .and_then(|()| copy_attributes(source, &meta, &file))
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

/// Whether another program has `path` open for writing. Programs of other users stay unseen.
#[cfg(all(unix, not(target_os = "macos")))]
fn is_open_elsewhere(path: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let (Ok(meta), Some(name)) = (fs::metadata(path), path.file_name()) else {
        return false;
    };
    let entries = |folder: &Path| fs::read_dir(folder).into_iter().flatten().flatten();
    entries(Path::new("/proc"))
        .filter(|process| process.file_name().as_encoded_bytes()[0].is_ascii_digit())
        .flat_map(|process| entries(&process.path().join("fd")))
        .any(|open| {
            // The link shows how the file was opened, and leads to it whatever it is called now.
            fs::read_link(open.path()).is_ok_and(|target| target.file_name() == Some(name))
                && open
                    .metadata()
                    .is_ok_and(|link| link.permissions().mode() & 0o200 != 0)
                && fs::metadata(open.path())
                    .is_ok_and(|file| (file.dev(), file.ino()) == (meta.dev(), meta.ino()))
        })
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
    let own = std::process::id() as i32;
    pids.iter().take(count).any(|&pid| pid != 0 && pid != own)
}

/// Whether another program has `path` open for writing: Windows then refuses to open it for someone
/// who does not allow that.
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

#[cfg(unix)]
fn same_drive(_: &File, meta: &Metadata, other: &File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    if meta.dev() == other.metadata()?.dev() {
        Ok(())
    } else {
        Err(ErrorKind::CrossesDevices.into())
    }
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
fn same_drive(file: &File, _meta: &Metadata, other: &File) -> io::Result<()> {
    let (file, other) = (file_information(file)?, file_information(other)?);
    if file.dwVolumeSerialNumber == other.dwVolumeSerialNumber {
        Ok(())
    } else {
        Err(ErrorKind::CrossesDevices.into())
    }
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
                .map(|entry| entry.unwrap())
                .filter(|entry| !is_left_behind(&entry.file_name()))
                .map(|entry| fs::read_to_string(entry.path()).unwrap())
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

    /// Another program saves in place at a different moment of the replacement in each round.
    #[test]
    fn no_save_is_lost_whenever_it_happens() {
        let dir = Dir::new();
        let mut writer = dir.writer();
        for round in 0..300_u64 {
            fs::write(dir.note(), "as read").unwrap();
            let user = format!("user text {round}");
            let (note, text) = (dir.note(), user.clone());
            let delay = Duration::from_nanos(round * 10_000);
            let saved = std::thread::spawn(move || {
                let started = std::time::Instant::now();
                while started.elapsed() < delay {}
                fs::write(note, text).unwrap();
            });
            replace(&mut writer, &dir.note()).unwrap();
            saved.join().unwrap();
            assert!(writer.settle(KEEP_DISPLACED_MS, |_| Some(())).is_empty());
            assert_eq!(fs::read_to_string(dir.note()).unwrap(), user, "round {round}");
        }
        assert_eq!(dir.vault_files(), 1);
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
        let open = OpenOptions::new().append(true).open(dir.note()).unwrap();
        assert!(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::InUse)));
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "as read");
        drop(open);
        let _reader = File::open(dir.note()).unwrap();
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
            assert_eq!(next.settle(KEEP_DISPLACED_MS, |_| Some(())).len(), usize::from(!late.is_empty()));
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

    #[test]
    fn a_note_on_another_drive_is_swapped_beside_itself() {
        let dir = Dir::new();
        fs::write(dir.note(), "as read").unwrap();
        let mut writer = dir.writer();
        writer.swap = Box::new(|note, other| {
            if note.parent() != other.parent() {
                return Err(ErrorKind::CrossesDevices.into());
            }
            swap_files(note, other)
        });
        assert!(matches!(replace(&mut writer, &dir.note()), Ok(Replaced::Done(_))));
        assert_eq!(fs::read_to_string(dir.note()).unwrap(), "new");
        assert_eq!(dir.vault_files(), 2);
        assert_eq!(left_behind_in(&dir.0.join("vault")).len(), 1);
        assert!(left_behind_in(&dir.0.join("originals")).is_empty());
        writer.settle(KEEP_DISPLACED_MS, |_| Some(()));
        assert_eq!(dir.vault_files(), 1);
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
}
