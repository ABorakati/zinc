//! Attachment file sync with a WebDAV server: which files it has, and moving one attachment.
//!
//! The rules for what to move (new, changed on one side, changed on both) are those of
//! [`crate::websync::service`]; its `download_one` and `upload_file` come here when a WebDAV server is in use.

use std::cell::RefCell;
use std::collections::HashSet;

use unicode_normalization::UnicodeNormalization;

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{FsBackend, HttpBackend};
use zn_base::util::base64::decode_base64;
use zn_db::files::storage::{join_rel, path_basename, path_dirname};

use crate::import::resolve_files::md5_bytes;
#[cfg(not(target_arch = "wasm32"))]
use crate::import::resolve_files::md5_reader;
#[cfg(not(target_arch = "wasm32"))]
use crate::websync::service::{clear_active_part, record_active_part};
use crate::websync::service::{
    FilesContext, ImportedAttachment, file_mtime_ms, keep_whole_pdf, percent_decode_lossy, put_file, set_attachment_path,
    record_file_base, set_file_base, set_item_file, without_outbox,
};
use crate::websync::webdav::{FileProperties, WebDavStorage};
use crate::websync::zip::{
    ZipFile, ZipWriteEntry, entry_target, read_zip, safe_entry_name, write_zip,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::websync::zip::{ZipStreamEntry, write_zip_from_readers};

/// A WebDAV server and the attachments it holds, listed once per sync. Asking for every
/// attachment on its own would take one request each.
pub struct WebDavFiles<'a> {
    pub storage: &'a WebDavStorage,
    stored: RefCell<HashSet<String>>,
}

impl<'a> WebDavFiles<'a> {
    pub fn open(http: &dyn HttpBackend, storage: &'a WebDavStorage) -> CoreResult<Self> {
        Ok(Self {
            storage,
            stored: RefCell::new(storage.stored_keys(http)?),
        })
    }

    pub(super) fn has(&self, key: &str) -> bool {
        self.stored.borrow().contains(key)
    }
}

/// The files in an archive, without Zotero's own hidden ones, by the names Zotero gives them.
fn attachment_entries(zip: &[u8]) -> CoreResult<Vec<ZipFile>> {
    let mut entries = read_zip(zip)?;
    for entry in &mut entries {
        // Old versions of Zotero wrote names that are not ASCII this way.
        if let Some(encoded) = entry.name.strip_suffix("%ZB64")
            && let Ok(bytes) = decode_base64(encoded)
            && let Ok(name) = String::from_utf8(bytes)
            && let Some(name) = safe_entry_name(&name)
        {
            entry.name = name;
        }
    }
    entries.retain(|entry| !entry.name.starts_with(".zotero"));
    Ok(entries)
}

/// Which entry is the attachment's own file: the one with its name, else the only file, else the
/// only web page (the rules of Zotero's `_processZipDownload`).
fn main_entry(entries: &[ZipFile], filename: &str) -> Option<usize> {
    let same = |name: &str| name.nfc().eq(filename.nfc());
    if let Some(index) = entries
        .iter()
        .position(|e| same(&e.name) || same(&percent_decode_lossy(&e.name)))
    {
        return Some(index);
    }
    if entries.len() == 1 {
        return Some(0);
    }
    let mut pages = entries.iter().enumerate().filter(|(_, e)| {
        let name = e.name.to_ascii_lowercase();
        name.ends_with(".html") || name.ends_with(".htm")
    });
    match (pages.next(), pages.next()) {
        (Some((index, _)), None) => Some(index),
        _ => None,
    }
}

fn set_file_mtime(path: &str, ms: i64) -> CoreResult<()> {
    let ms = u64::try_from(ms).unwrap_or(0);
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms);
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(time))
        .map_err(|e| CoreError::Io(e.to_string()))
}

/// Downloads an attachment into the storage folder, or only its main file to `conflict_copy`.
/// Returns the size of the archive.
pub(super) fn download_from_webdav(
    ctx: &FilesContext<'_>,
    webdav: &WebDavFiles<'_>,
    a: &ImportedAttachment,
    conflict_copy: Option<&str>,
) -> CoreResult<u64> {
    let gone = || CoreError::http(404, "the file is not on the WebDAV server");
    if !webdav.has(&a.key) {
        return Err(gone());
    }
    let properties = webdav.storage.properties(ctx.http, &a.key)?.ok_or_else(gone)?;
    let zip = webdav.storage.download(ctx.http, &a.key)?.ok_or_else(gone)?;
    let size = zip.len() as u64;
    let mut entries = attachment_entries(&zip)?;
    drop(zip);
    let main = main_entry(&entries, &a.filename)
        .map(|index| entries.swap_remove(index))
        .ok_or_else(|| {
            CoreError::Io("the archive on the WebDAV server does not contain the file".to_owned())
        })?;
    let md5 = md5_bytes(&main.data);
    if properties.md5.as_ref().is_some_and(|expected| *expected != md5) {
        return Err(CoreError::Io(
            "downloaded file does not match its checksum".to_owned(),
        ));
    }
    if let Some(copy) = conflict_copy {
        put_file(ctx.fs, copy, &main.data)?;
        return Ok(size);
    }

    keep_whole_pdf(ctx, a, &main.data)?;
    let dir = join_rel(ctx.storage_dir, &a.key);
    let target = join_rel(&dir, &a.filename);
    let main_target = entry_target(&dir, &a.filename);
    for entry in &entries {
        let path = entry_target(&dir, &entry.name);
        if let Some(path) = path.as_deref().filter(|_| path != main_target) {
            put_file(ctx.fs, path, &entry.data)?;
        }
    }
    put_file(ctx.fs, &target, &main.data)?;
    set_file_mtime(&target, properties.mtime)?;
    if !a.snapshot {
        set_file_base(ctx.db, ctx.fs, &a.key, &target, &md5)?;
    }
    // The file can be newer than the item: the computer that uploaded it tells zotero.org last.
    let item_is_current =
        a.mtime == Some(properties.mtime) && a.md5.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(&md5));
    without_outbox(ctx.db, || {
        set_attachment_path(ctx.db, &a.key, &target)?;
        if item_is_current {
            return Ok(());
        }
        set_item_file(ctx.db, &a.key, &md5, properties.mtime)
    })?;
    Ok(size)
}

/// The other files in the attachment's own folder, such as a snapshot's images, with their paths
/// below it. Hidden files, links and Zinc's conflict copies and partial downloads stay out.
fn files_beside(main: &str) -> CoreResult<Vec<(String, std::path::PathBuf)>> {
    fn walk(
        dir: &std::path::Path,
        prefix: &str,
        out: &mut Vec<(String, std::path::PathBuf)>,
    ) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            // Links are neither, so they are not followed.
            let kind = entry.file_type()?;
            if name.starts_with('.') {
                continue;
            }
            if kind.is_dir() {
                walk(&entry.path(), &format!("{prefix}{name}/"), out)?;
            } else if kind.is_file()
                && !name.contains(".conflict-")
                && !name.ends_with(".part")
                && !name.ends_with(".zn-part")
            {
                out.push((format!("{prefix}{name}"), entry.path()));
            }
        }
        Ok(())
    }

    let main = std::path::Path::new(main);
    let mut out = Vec::new();
    if let Some(dir) = main.parent() {
        walk(dir, "", &mut out).map_err(|e| CoreError::Io(e.to_string()))?;
    }
    out.retain(|(_, path)| path != main);
    out.sort();
    Ok(out)
}

/// The archive Zotero expects: the attachment's file under the item's file name, and what else is
/// in its folder.
fn attachment_zip(
    fs: &dyn FsBackend,
    a: &ImportedAttachment,
    path: &str,
    main: &[u8],
) -> CoreResult<Vec<u8>> {
    // A file kept elsewhere can have unrelated files around it.
    let own_folder = path_basename(&path_dirname(path)) == a.key;
    let mut others = Vec::new();
    if own_folder {
        for (name, other) in files_beside(path)? {
            if name != a.filename {
                others.push((name, fs.read_bytes(&other.to_string_lossy())?));
            }
        }
    }
    let mut entries = vec![ZipWriteEntry { name: &a.filename, data: main, deflate: true }];
    entries.extend(
        others
            .iter()
            .map(|(name, data)| ZipWriteEntry { name, data, deflate: true }),
    );
    Ok(write_zip(&entries)?)
}

/// Uploads an attachment's files. `replaces` is the MD5 of the file it may replace on the server;
/// any other file there is left alone. The item's new MD5 and time are queued for zotero.org,
/// which is how other computers learn about the file.
pub(super) fn upload_to_webdav(
    ctx: &FilesContext<'_>,
    webdav: &WebDavFiles<'_>,
    a: &ImportedAttachment,
    replaces: Option<&str>,
) -> CoreResult<()> {
    let path = a
        .path
        .as_deref()
        .ok_or_else(|| CoreError::InvalidInput("missing attachment path".to_owned()))?;
    // Taken before reading and kept for the record below: a change made here while the file is
    // uploaded then looks new to the next sync.
    let mtime = file_mtime_ms(path).unwrap_or_else(|| ctx.client.now_ms());
    #[cfg(not(target_arch = "wasm32"))]
    let mut opened_main: Option<std::fs::File> = None;
    let (md5, size, preloaded): (String, u64, Option<Vec<u8>>) = {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(opened) = ctx.fs.open_read(path) {
            let mut file =
                opened.map_err(|e| CoreError::Io(format!("could not read local file: {e}")))?;
            let (hash, len) = md5_reader(&mut file)
                .map_err(|e| CoreError::Io(format!("could not read local file: {e}")))?;
            opened_main = Some(file);
            (hash, len, None)
        } else {
            let bytes = ctx.fs.read_bytes(path)?;
            let len = bytes.len() as u64;
            (md5_bytes(&bytes), len, Some(bytes))
        }
        #[cfg(target_arch = "wasm32")]
        {
            let bytes = ctx.fs.read_bytes(path)?;
            let len = bytes.len() as u64;
            (md5_bytes(&bytes), len, Some(bytes))
        }
    };
    // An unchanged file keeps the time its item has, so other computers see no change.
    let recorded = a.mtime.filter(|_| a.md5.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(&md5)));
    let mut uploaded = FileProperties { mtime: recorded.unwrap_or(mtime), md5: Some(md5) };

    let mut on_server = webdav.storage.properties(ctx.http, &a.key)?;
    // Not complete when the files were listed: either its archive is missing, or another computer
    // uploaded it since.
    if on_server.is_some() && !webdav.has(&a.key) {
        on_server = if webdav.storage.has_archive(ctx.http, &a.key)? {
            webdav.storage.properties(ctx.http, &a.key)?
        } else {
            None
        };
    }
    match on_server {
        // Already there: an earlier sync stopped before it recorded the upload.
        Some(server) if server.md5 == uploaded.md5 => uploaded.mtime = server.mtime,
        server => {
            let may_replace = server.is_none_or(|server| match (&server.md5, replaces) {
                (Some(md5), Some(replaces)) => md5.eq_ignore_ascii_case(replaces),
                (None, Some(_)) => a.mtime == Some(server.mtime),
                (_, None) => false,
            });
            if !may_replace {
                return Err(CoreError::http(
                    412,
                    "another computer changed the file on the WebDAV server; it was not replaced",
                ));
            }
            #[cfg(not(target_arch = "wasm32"))]
            let streamed = if let Some(mut main_file) = opened_main.take() {
                let tmp_zip = format!("{path}.zn-part");
                if let Some(opened_zip) = ctx.fs.open_write(&tmp_zip) {
                    let mut zip_out = opened_zip.map_err(|e| {
                        CoreError::Io(format!("could not create temporary file: {e}"))
                    })?;
                    record_active_part(ctx.db, &tmp_zip);
                    let upload_res = (|| -> CoreResult<()> {
                        std::io::Seek::seek(&mut main_file, std::io::SeekFrom::Start(0))
                            .map_err(|e| {
                                CoreError::Io(format!("could not read local file: {e}"))
                            })?;
                        let own_folder = path_basename(&path_dirname(path)) == a.key;
                        let mut side_files: Vec<(String, std::fs::File)> = Vec::new();
                        if own_folder {
                            for (name, other) in files_beside(path)? {
                                if name != a.filename {
                                    let other_s = other.to_string_lossy();
                                    let f = ctx
                                        .fs
                                        .open_read(&other_s)
                                        .ok_or_else(|| {
                                            CoreError::Io(
                                                "could not read local file: vanished".to_owned(),
                                            )
                                        })?
                                        .map_err(|e| {
                                            CoreError::Io(format!(
                                                "could not read local file: {e}"
                                            ))
                                        })?;
                                    side_files.push((name, f));
                                }
                            }
                        }
                        let mut entries: Vec<ZipStreamEntry<'_>> =
                            Vec::with_capacity(1 + side_files.len());
                        entries.push(ZipStreamEntry {
                            name: &a.filename,
                            reader: &mut main_file,
                            deflate: true,
                            expected_md5: uploaded.md5.as_deref(),
                        });
                        for (name, f) in &mut side_files {
                            entries.push(ZipStreamEntry {
                                name: name.as_str(),
                                reader: f,
                                deflate: true,
                                expected_md5: None,
                            });
                        }
                        let zip_len = write_zip_from_readers(&mut zip_out, &mut entries)?;
                        drop(entries);
                        drop(side_files);
                        drop(main_file);
                        drop(zip_out);

                        let mut zip_read = ctx
                            .fs
                            .open_read(&tmp_zip)
                            .ok_or_else(|| {
                                CoreError::Io(
                                    "could not read local file: temp zip vanished".to_owned(),
                                )
                            })?
                            .map_err(|e| {
                                CoreError::Io(format!("could not read local file: {e}"))
                            })?;
                        webdav
                            .storage
                            .upload_stream(ctx.http, &a.key, &mut zip_read, zip_len, &uploaded)
                    })();
                    let _ = ctx.fs.remove_file(&tmp_zip);
                    clear_active_part(ctx.db);
                    upload_res?;
                    webdav.stored.borrow_mut().insert(a.key.clone());
                    true
                } else {
                    false
                }
            } else {
                false
            };
            #[cfg(target_arch = "wasm32")]
            let streamed = false;

            if !streamed {
                let bytes = match preloaded {
                    Some(b) => b,
                    None => ctx
                        .fs
                        .read_bytes(path)
                        .map_err(|e| CoreError::Io(format!("could not read local file: {e}")))?,
                };
                if uploaded.md5.as_deref() != Some(md5_bytes(&bytes).as_str()) {
                    return Err(CoreError::Io(
                        "attachment file changed before upload".to_owned(),
                    ));
                }
                let zip = attachment_zip(ctx.fs, a, path, &bytes)?;
                drop(bytes);
                webdav.storage.upload(ctx.http, &a.key, zip, &uploaded)?;
                webdav.stored.borrow_mut().insert(a.key.clone());
            }
        }
    }

    let md5 = uploaded.md5.unwrap_or_default();
    if !a.snapshot {
        record_file_base(ctx.db, &a.key, &md5, mtime, size)?;
    }
    if !a.md5.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(&md5))
        || a.mtime != Some(uploaded.mtime)
    {
        set_item_file(ctx.db, &a.key, &md5, uploaded.mtime)?;
    }
    Ok(())
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use serde_json::{Value, json};
    use zn_base::traits::{SqlBackend, SqlValue};
    use zn_db::db::items::{CreateItemOptions, create_item};
    use zn_db::db::libraries::USER_LIBRARY;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::files::storage::NativeFs;

    use super::*;
    use crate::websync::client::{ClientOptions, ZoteroWebClient};
    use crate::websync::service::{
        FileJob, FileRedirect, ReconcileResult, base_name, download_missing,
        imported_attachments, reconcile_files, upload_missing,
    };
    use crate::websync::state::get_state;
    use crate::websync::webdav::FileProperties;
    use crate::websync::webdav::fake::FakeDav;
    use crate::websync::zip::{ZipWriteEntry, write_zip};

    const MTIME: i64 = 1_766_700_000_123;

    /// A library, its storage folder and a WebDAV server. Any request to zotero.org fails the test.
    struct Rig {
        db: RusqliteBackend,
        dir: PathBuf,
        dav: FakeDav,
        storage: WebDavStorage,
        client: ZoteroWebClient,
    }

    impl Rig {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("zn-webdav-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self {
                db: RusqliteBackend::open_library(":memory:").unwrap(),
                dir,
                dav: FakeDav::new(),
                storage: FakeDav::storage(),
                client: ZoteroWebClient::new(ClientOptions::with_key_getter(Arc::new(|| {
                    panic!("zotero.org must not be asked for files")
                }))),
            }
        }

        fn sync<R>(&self, run: impl FnOnce(&FilesContext<'_>) -> R) -> R {
            let webdav = WebDavFiles::open(&self.dav, &self.storage).unwrap();
            self.sync_with(Some(&webdav), run)
        }

        /// Without a WebDAV server, the files belong on zotero.org.
        fn sync_with<R>(
            &self,
            webdav: Option<&WebDavFiles<'_>>,
            run: impl FnOnce(&FilesContext<'_>) -> R,
        ) -> R {
            run(&FilesContext {
                db: &self.db,
                fs: &NativeFs,
                http: &self.dav,
                client: &self.client,
                user_id: 42,
                ref_lib: None,
                storage_dir: self.dir.to_str().unwrap(),
                file_redirect: FileRedirect::Manual,
                should_stop: None,
                webdav,
            })
        }

        fn download(&self) -> FileJob {
            let mut job = FileJob::default();
            self.sync(|ctx| download_missing(ctx, &mut job)).unwrap();
            job
        }

        fn reconcile(&self, upload: bool) -> ReconcileResult {
            self.sync(|ctx| reconcile_files(ctx, upload)).unwrap()
        }

        /// An item as it arrives from zotero.org, with nothing waiting to be sent.
        fn item(&self, key: &str, link_mode: &str, filename: &str, md5: Option<&str>) {
            let content_type = if filename.ends_with(".html") { "text/html" } else { "text/plain" };
            let mut data = json!({
                "itemType": "attachment", "linkMode": link_mode, "title": filename,
                "contentType": content_type, "filename": filename,
            });
            if let Some(md5) = md5 {
                data["md5"] = json!(md5);
                data["mtime"] = json!(MTIME);
            }
            create_item(
                &self.db,
                data.as_object().unwrap(),
                Some(USER_LIBRARY),
                CreateItemOptions { key: Some(key.to_owned()), ..Default::default() },
            )
            .unwrap();
            self.db
                .execute(
                    "INSERT INTO websync_versions(type, key, version) VALUES('item', ?, 1)",
                    &[SqlValue::Text(key.to_owned())],
                )
                .unwrap();
            self.db.execute("DELETE FROM sync_outbox", &[]).unwrap();
        }

        fn on_server(&self, key: &str, files: &[(&str, &[u8])], md5: &str, mtime: i64) {
            let entries: Vec<_> = files
                .iter()
                .map(|&(name, data)| ZipWriteEntry { name, data, deflate: true })
                .collect();
            let properties = FileProperties { mtime, md5: Some(md5.to_owned()) };
            self.storage
                .upload(&self.dav, key, write_zip(&entries).unwrap(), &properties)
                .unwrap();
        }

        /// Tells the library where the attachment's file is.
        fn local(&self, key: &str, rel: &str) {
            let path = self.path(rel);
            without_outbox(&self.db, || {
                set_attachment_path(&self.db, key, path.to_str().unwrap())
            })
            .unwrap();
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.dir.join(rel)
        }

        fn read(&self, rel: &str) -> Option<Vec<u8>> {
            std::fs::read(self.path(rel)).ok()
        }

        fn item_file(&self, key: &str) -> (Option<String>, Option<i64>) {
            let rows = self
                .db
                .query_rows("SELECT data FROM items WHERE key = ?", &[SqlValue::Text(key.to_owned())])
                .unwrap();
            let data: Value = serde_json::from_str(rows[0].get_str("data").unwrap()).unwrap();
            (data["md5"].as_str().map(str::to_owned), data["mtime"].as_i64())
        }

        /// Whether the library remembers which file was last the same here and on the server.
        fn has_file_base(&self, key: &str) -> bool {
            get_state(&self.db, &base_name(key)).unwrap().is_some()
        }

        fn waiting_to_be_sent(&self) -> Vec<String> {
            let rows = self.db.query_rows("SELECT key FROM sync_outbox ORDER BY key", &[]).unwrap();
            rows.iter().filter_map(|r| r.get_str("key").map(str::to_owned)).collect()
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn mtime_of(path: &std::path::Path) -> i64 {
        let modified = std::fs::metadata(path).unwrap().modified().unwrap();
        i64::try_from(modified.duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap()
    }

    #[test]
    fn a_missing_file_arrives_with_its_time() {
        let rig = Rig::new();
        let md5 = md5_bytes(b"paper");
        rig.item("PAPER234", "imported_file", "paper.txt", Some(&md5));
        rig.item("NOFILE23", "imported_file", "never-uploaded.txt", Some(&md5));
        rig.on_server("PAPER234", &[("paper.txt", b"paper")], &md5, MTIME);

        let job = rig.download();
        assert_eq!((job.done, job.failed), (1, 1));
        assert_eq!(rig.read("PAPER234/paper.txt").unwrap(), b"paper");
        assert_eq!(mtime_of(&rig.path("PAPER234/paper.txt")), MTIME);
        assert!(
            !rig.dav.log.borrow().iter().any(|line| line.contains("NOFILE23")),
            "the listing already says the file is not there"
        );
        assert!(rig.waiting_to_be_sent().is_empty());

        // The next sync finds nothing to do.
        assert_eq!(rig.reconcile(false), ReconcileResult::default());
    }

    #[test]
    fn a_snapshot_arrives_with_its_folder() {
        let rig = Rig::new();
        let md5 = md5_bytes(b"<html>");
        rig.item("SNAP2345", "imported_url", "page.html", Some(&md5));
        rig.on_server(
            "SNAP2345",
            &[
                ("page.html", b"<html>"),
                ("images/page.html", b"frame"),
                (".zotero-ft-cache", b"words"),
                ("../../escape.txt", b"no"),
            ],
            &md5,
            MTIME,
        );
        assert_eq!(rig.download().done, 1);
        assert_eq!(rig.read("SNAP2345/page.html").unwrap(), b"<html>");
        assert_eq!(rig.read("SNAP2345/images/page.html").unwrap(), b"frame");
        assert_eq!(rig.read("SNAP2345/.zotero-ft-cache"), None);
        assert_eq!(rig.read("escape.txt"), None);
    }

    #[test]
    fn the_main_file_is_found_under_the_names_zotero_wrote() {
        let entry = |name: &str| ZipFile { name: name.to_owned(), data: Vec::new() };
        // Decomposed and composed "ü".
        assert_eq!(main_entry(&[entry("a"), entry("u\u{308}.pdf")], "\u{fc}.pdf"), Some(1));
        assert_eq!(main_entry(&[entry("a"), entry("my%20paper.pdf")], "my paper.pdf"), Some(1));
        assert_eq!(main_entry(&[entry("old name.pdf")], "new name.pdf"), Some(0));
        assert_eq!(main_entry(&[entry("a.css"), entry("b.html")], "c.html"), Some(1));
        assert_eq!(main_entry(&[entry("a.html"), entry("b.html")], "c.html"), None);
        assert_eq!(main_entry(&[], "c.html"), None);

        // base64 of "é.pdf"
        let zip = write_zip(&[ZipWriteEntry { name: "w6kucGRm%ZB64", data: b"x", deflate: false }]);
        assert_eq!(attachment_entries(&zip.unwrap()).unwrap()[0].name, "\u{e9}.pdf");
    }

    #[test]
    fn a_damaged_file_is_not_kept() {
        let rig = Rig::new();
        let md5 = md5_bytes(b"paper");
        rig.item("PAPER234", "imported_file", "paper.txt", Some(&md5));
        rig.on_server("PAPER234", &[("paper.txt", b"half")], &md5, MTIME);
        assert_eq!(rig.download().failed, 1);
        assert_eq!(rig.read("PAPER234/paper.txt"), None);
    }

    #[test]
    fn a_newer_file_replaces_an_unchanged_one_and_never_an_edited_one() {
        let rig = Rig::new();
        let (old, new) = (md5_bytes(b"old"), md5_bytes(b"new"));
        for key in ["SAME2345", "EDIT2345"] {
            rig.item(key, "imported_file", "paper.txt", Some(&old));
            rig.on_server(key, &[("paper.txt", b"old")], &old, MTIME);
        }
        assert_eq!(rig.download().done, 2);

        std::fs::write(rig.path("EDIT2345/paper.txt"), b"edited here").unwrap();
        for key in ["SAME2345", "EDIT2345"] {
            rig.on_server(key, &[("paper.txt", b"new")], &new, MTIME + 5000);
            without_outbox(&rig.db, || set_item_file(&rig.db, key, &new, MTIME + 5000)).unwrap();
        }
        let result = rig.reconcile(true);
        assert_eq!((result.downloaded, result.conflicts, result.failed), (1, 1, 0));
        assert_eq!(rig.read("SAME2345/paper.txt").unwrap(), b"new");
        assert_eq!(mtime_of(&rig.path("SAME2345/paper.txt")), MTIME + 5000);
        assert_eq!(rig.read("EDIT2345/paper.txt").unwrap(), b"edited here");
        let copy = format!("EDIT2345/paper.conflict-{}.txt", &new[..8]);
        assert_eq!(rig.read(&copy).unwrap(), b"new");
    }

    #[test]
    fn a_file_newer_than_its_item_settles_after_one_download() {
        let rig = Rig::new();
        let new = md5_bytes(b"new");
        rig.item("PAPER234", "imported_file", "paper.txt", Some(&md5_bytes(b"old")));
        rig.on_server("PAPER234", &[("paper.txt", b"new")], &new, MTIME + 5000);
        assert_eq!(rig.download().done, 1);
        assert_eq!(rig.item_file("PAPER234"), (Some(new), Some(MTIME + 5000)));
        assert_eq!(rig.reconcile(true), ReconcileResult::default());
    }

    fn names_in(zip: &[u8]) -> Vec<String> {
        read_zip(zip).unwrap().into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn a_download_of_the_same_file_with_another_time_updates_the_item() {
        let rig = Rig::new();
        let md5 = md5_bytes(b"paper");
        rig.item("PAPER234", "imported_file", "paper.txt", Some(&md5));
        rig.on_server("PAPER234", &[("paper.txt", b"paper")], &md5, MTIME + 5000);
        assert_eq!(rig.download().done, 1);
        assert_eq!(rig.item_file("PAPER234"), (Some(md5), Some(MTIME + 5000)));
    }

    #[test]
    fn a_new_file_is_uploaded_once_and_its_item_is_sent() {
        let rig = Rig::new();
        rig.item("PAPER234", "imported_url", "paper.txt", None);
        std::fs::create_dir_all(rig.path("elsewhere")).unwrap();
        std::fs::write(rig.path("elsewhere/renamed.txt"), b"paper").unwrap();
        std::fs::write(rig.path("elsewhere/unrelated.txt"), b"private").unwrap();
        rig.local("PAPER234", "elsewhere/renamed.txt");

        assert_eq!(rig.sync(upload_missing).unwrap(), (1, 0));
        let md5 = md5_bytes(b"paper");
        let mtime = mtime_of(&rig.path("elsewhere/renamed.txt"));
        assert_eq!(
            rig.storage.properties(&rig.dav, "PAPER234").unwrap(),
            Some(FileProperties { mtime, md5: Some(md5.clone()) })
        );
        assert!(
            !rig.dav.log.borrow().iter().any(|line| !line.starts_with("PUT") && line.ends_with(".zip")),
            "the archive of a new file is not asked for"
        );
        assert_eq!(names_in(&rig.dav.file("PAPER234.zip").unwrap()), ["paper.txt"]);
        assert_eq!(rig.item_file("PAPER234"), (Some(md5), Some(mtime)));
        assert_eq!(rig.waiting_to_be_sent(), ["PAPER234"]);

        assert_eq!(rig.sync(upload_missing).unwrap(), (0, 0));
        assert_eq!(rig.reconcile(true), ReconcileResult::default());
    }

    #[test]
    fn a_snapshot_is_uploaded_with_its_folder() {
        let rig = Rig::new();
        rig.item("SNAP2345", "imported_url", "page.html", None);
        std::fs::create_dir_all(rig.path("SNAP2345/images")).unwrap();
        for (name, data) in [
            ("page.html", "<html>"),
            ("images/a.png", "png"),
            (".zotero-ft-cache", "words"),
            ("page.conflict-12345678.html", "copy"),
            ("page.html.part", "half"),
        ] {
            std::fs::write(rig.path("SNAP2345").join(name), data).unwrap();
        }
        rig.local("SNAP2345", "SNAP2345/page.html");
        // zotero.org gets no web pages, and the test fails if it is asked.
        assert_eq!(rig.sync_with(None, upload_missing).unwrap(), (0, 0));
        assert_eq!(rig.sync(upload_missing).unwrap(), (1, 0));
        assert_eq!(names_in(&rig.dav.file("SNAP2345.zip").unwrap()), ["page.html", "images/a.png"]);
        assert!(!rig.has_file_base("SNAP2345"), "a web page is not compared by its main file");
    }

    #[test]
    fn an_edit_here_replaces_only_the_file_it_started_from() {
        let rig = Rig::new();
        let old = md5_bytes(b"old");
        for key in ["MINE2345", "BOTH2345"] {
            rig.item(key, "imported_file", "paper.txt", Some(&old));
            rig.on_server(key, &[("paper.txt", b"old")], &old, MTIME);
        }
        assert_eq!(rig.download().done, 2);
        for key in ["MINE2345", "BOTH2345"] {
            std::fs::write(rig.path(key).join("paper.txt"), b"edited here").unwrap();
        }
        // Another computer uploaded this one and has not told zotero.org yet.
        let other = md5_bytes(b"edited there");
        rig.on_server("BOTH2345", &[("paper.txt", b"edited there")], &other, MTIME + 5000);

        assert_eq!(rig.reconcile(false), ReconcileResult::default(), "uploading is off");
        let result = rig.reconcile(true);
        assert_eq!((result.uploaded, result.failed), (1, 1));
        let md5_on_server = |key| rig.storage.properties(&rig.dav, key).unwrap().unwrap().md5;
        assert_eq!(md5_on_server("MINE2345"), Some(md5_bytes(b"edited here")));
        assert_eq!(md5_on_server("BOTH2345"), Some(other));
        assert_eq!(rig.read("BOTH2345/paper.txt").unwrap(), b"edited here");
        assert_eq!(rig.waiting_to_be_sent(), ["MINE2345"]);
    }

    /// Files written by very old versions of Zotero have no MD5: their time decides.
    #[test]
    fn an_edit_replaces_a_file_without_md5_only_if_its_time_is_the_same() {
        let rig = Rig::new();
        let old = md5_bytes(b"old");
        for key in ["SAME2345", "LATER234"] {
            rig.item(key, "imported_file", "paper.txt", Some(&old));
            rig.on_server(key, &[("paper.txt", b"old")], &old, MTIME);
        }
        assert_eq!(rig.download().done, 2);
        for (key, mtime) in [("SAME2345", MTIME), ("LATER234", MTIME + 5000)] {
            rig.dav.put_file(&format!("{key}.prop"), format!("<mtime>{mtime}</mtime>").as_bytes());
            std::fs::write(rig.path(key).join("paper.txt"), b"edited here").unwrap();
        }
        let result = rig.reconcile(true);
        assert_eq!((result.uploaded, result.failed), (1, 1));
        let md5_on_server = |key| rig.storage.properties(&rig.dav, key).unwrap().unwrap().md5;
        assert_eq!(md5_on_server("SAME2345"), Some(md5_bytes(b"edited here")));
        assert_eq!(md5_on_server("LATER234"), None);
    }

    #[test]
    fn an_item_takes_the_time_of_the_same_file_on_the_server() {
        let rig = Rig::new();
        let md5 = md5_bytes(b"paper");
        rig.item("PAPER234", "imported_file", "paper.txt", Some(&md5));
        std::fs::write(rig.path("paper.txt"), b"paper").unwrap();
        rig.local("PAPER234", "paper.txt");
        rig.on_server("PAPER234", &[("paper.txt", b"paper")], &md5, MTIME + 5000);
        rig.sync(|ctx| {
            let all = imported_attachments(ctx.db, USER_LIBRARY).unwrap();
            upload_to_webdav(ctx, ctx.webdav.unwrap(), &all[0], None).unwrap();
        });
        assert_eq!(rig.item_file("PAPER234"), (Some(md5), Some(MTIME + 5000)));
    }

    #[test]
    fn files_synced_with_zotero_org_before_are_uploaded_after_switching() {
        let rig = Rig::new();
        for (key, link_mode, name) in [
            ("PAPER234", "imported_file", "paper.txt"),
            ("SNAP2345", "imported_url", "page.html"),
        ] {
            rig.item(key, link_mode, name, Some(&md5_bytes(b"same")));
            std::fs::create_dir_all(rig.path(key)).unwrap();
            std::fs::write(rig.path(key).join(name), b"same").unwrap();
            rig.local(key, &format!("{key}/{name}"));
        }
        assert_eq!(rig.reconcile(false).uploaded, 0);
        let result = rig.reconcile(true);
        assert_eq!((result.uploaded, result.failed), (2, 0));
        for key in ["PAPER234", "SNAP2345"] {
            assert_eq!(rig.storage.properties(&rig.dav, key).unwrap().unwrap().mtime, MTIME);
        }
        assert!(rig.waiting_to_be_sent().is_empty(), "the items did not change");
        assert_eq!(rig.reconcile(true), ReconcileResult::default());
    }

    #[test]
    fn an_upload_that_was_not_recorded_is_not_sent_again() {
        let rig = Rig::new();
        rig.item("PAPER234", "imported_file", "paper.txt", None);
        std::fs::write(rig.path("paper.txt"), b"paper").unwrap();
        rig.local("PAPER234", "paper.txt");
        let md5 = md5_bytes(b"paper");
        rig.on_server("PAPER234", &[("paper.txt", b"paper")], &md5, MTIME);
        rig.dav.log.borrow_mut().clear();

        rig.sync(upload_missing).unwrap();
        assert!(!rig.dav.log.borrow().iter().any(|line| line.starts_with("PUT")));
        assert!(rig.has_file_base("PAPER234"));
        assert_eq!(rig.item_file("PAPER234"), (Some(md5), Some(MTIME)));
        assert_eq!(rig.waiting_to_be_sent(), ["PAPER234"]);
    }

    #[test]
    fn a_file_uploaded_elsewhere_during_the_sync_is_left_alone() {
        let rig = Rig::new();
        rig.item("PAPER234", "imported_file", "paper.txt", None);
        std::fs::write(rig.path("paper.txt"), b"mine").unwrap();
        rig.local("PAPER234", "paper.txt");
        let theirs = md5_bytes(b"theirs");
        let result = rig.sync(|ctx| {
            rig.on_server("PAPER234", &[("paper.txt", b"theirs")], &theirs, MTIME);
            upload_missing(ctx).unwrap()
        });
        assert_eq!(result, (0, 1));
        let server = rig.storage.properties(&rig.dav, "PAPER234").unwrap().unwrap();
        assert_eq!(server.md5, Some(theirs));

        // Properties without their archive do not stand in the way.
        rig.dav.files.borrow_mut().retain(|name, _| !name.ends_with(".zip"));
        assert_eq!(rig.sync(upload_missing).unwrap(), (1, 0));
    }
}
