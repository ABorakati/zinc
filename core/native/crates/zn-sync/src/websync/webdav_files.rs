//! Attachment file sync with a WebDAV server: which files it has, and moving one attachment.
//!
//! The rules for what to move (new, changed on one side, changed on both) are those of
//! [`crate::websync::service`]; its `download_one` comes here when a WebDAV server is in use.

use std::cell::RefCell;
use std::collections::HashSet;

use unicode_normalization::UnicodeNormalization;

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::HttpBackend;
use zn_base::util::base64::decode_base64;
use zn_db::files::storage::join_rel;

use crate::import::resolve_files::md5_bytes;
use crate::websync::service::{
    FilesContext, ImportedAttachment, percent_decode_lossy, put_file, set_attachment_path,
    set_file_base, set_item_file, without_outbox,
};
use crate::websync::webdav::WebDavStorage;
use crate::websync::zip::{ZipFile, entry_target, read_zip, safe_entry_name};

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

    fn has(&self, key: &str) -> bool {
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

#[cfg(not(target_arch = "wasm32"))]
fn set_file_mtime(path: &str, ms: i64) -> CoreResult<()> {
    let ms = u64::try_from(ms).unwrap_or(0);
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms);
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(time))
        .map_err(|e| CoreError::Io(e.to_string()))
}

/// The browser's file storage keeps no modification times.
#[cfg(target_arch = "wasm32")]
fn set_file_mtime(_path: &str, _ms: i64) -> CoreResult<()> {
    Ok(())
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

#[cfg(all(test, not(target_arch = "wasm32")))]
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
        FileJob, FileRedirect, ReconcileResult, download_missing, reconcile_files,
    };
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
                webdav: Some(&webdav),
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
}
