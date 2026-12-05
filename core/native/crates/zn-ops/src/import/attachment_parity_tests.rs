//! Ports of `core/test/translate/import-attachments.test.ts`: files named by an import are copied only from
//! the folder the import file came from. (The TypeScript test calls `saveImported` of the translator import;
//! here the same attachments go through the shared importer, `Run::add_item`.)

use super::*;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::{FilesConfig, NativeFs};

struct Fixture {
    root: PathBuf,
    base: PathBuf,
    outside: PathBuf,
    db: RusqliteBackend,
}

impl Fixture {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "zn-ops-import-attachments-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        let base = root.join("import");
        let outside = root.join("elsewhere");
        std::fs::create_dir_all(base.join("files")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(base.join("files").join("ok.pdf"), b"%PDF-1.4 inside").unwrap();
        std::fs::write(outside.join("secret.pdf"), b"%PDF-1.4 outside").unwrap();
        Self {
            root,
            base,
            outside,
            db: RusqliteBackend::open_library(":memory:").unwrap(),
        }
    }

    /// Import one book with one attachment, as `run(attachment)` of the TypeScript test does.
    /// Returns the number of attachments created and the errors.
    fn run(&self, attachment: ParsedAttachment) -> (usize, Vec<String>) {
        self.run_all(vec![attachment])
    }

    /// The same with several attachments on the one book.
    fn run_all(&self, attachments: Vec<ParsedAttachment>) -> (usize, Vec<String>) {
        let env = FileEnv::new(None, FilesConfig::default(), None)
            .with_storage_dir(self.root.join("storage").to_string_lossy().into_owned());
        let mut req = ImportTextRequest::new("x");
        req.base_path = Some(self.base.clone());
        let mut run = Run::new(&self.db, &NativeFs, &env, &req, USER_LIBRARY, None);
        let data = serde_json::json!({ "itemType": "book", "title": "Book" });
        run.add_item(
            "item 1",
            data.as_object().unwrap().clone(),
            &[],
            &attachments,
            &[],
        )
        .unwrap();
        (run.attachments, run.errors)
    }

    fn attachment_items(&self) -> i64 {
        self.db
            .query_rows(
                "SELECT count(*) AS n FROM items WHERE item_type = 'attachment'",
                &[],
            )
            .unwrap()[0]
            .get_i64("n")
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn attachment(title: &str, path: String, content_type: Option<&str>) -> ParsedAttachment {
    ParsedAttachment {
        title: Some(title.to_owned()),
        url: None,
        path: Some(path),
        content_type: content_type.map(str::to_owned),
    }
}

/// `file:///C:/dir/a.pdf` on Windows, `file:///dir/a.pdf` elsewhere.
fn file_url(path: &Path) -> String {
    let slashed = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !slashed.starts_with('/') {
        out.push('/');
    }
    for b in slashed.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b':' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[test]
fn a_file_inside_the_import_folder_is_copied() {
    let f = Fixture::new();
    let (attachments, errors) = f.run(attachment(
        "inside",
        "files/ok.pdf".to_owned(),
        Some("application/pdf"),
    ));
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(attachments, 1);
    assert_eq!(f.attachment_items(), 1);
}

#[test]
fn a_file_url_inside_the_import_folder_is_copied() {
    let f = Fixture::new();
    let url = file_url(&f.base.join("files").join("ok.pdf"));
    let (attachments, errors) = f.run(attachment("inside url", url, Some("application/pdf")));
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(attachments, 1);
    assert_eq!(f.attachment_items(), 1);
}

#[test]
fn an_absolute_path_outside_the_import_folder_is_refused() {
    let f = Fixture::new();
    let secret = f.outside.join("secret.pdf").to_string_lossy().into_owned();
    let (attachments, errors) = f.run(attachment("abs", secret, None));
    assert_eq!(attachments, 0);
    assert!(
        errors.join("\n").contains("outside the folder"),
        "{errors:?}"
    );
    assert_eq!(f.attachment_items(), 0);
}

#[test]
fn a_file_url_outside_the_import_folder_is_refused() {
    let f = Fixture::new();
    let url = file_url(&f.outside.join("secret.pdf"));
    let (attachments, errors) = f.run(attachment("url", url, None));
    assert_eq!(attachments, 0);
    assert!(
        errors.join("\n").contains("outside the folder"),
        "{errors:?}"
    );
    assert_eq!(f.attachment_items(), 0);
}

#[test]
fn a_dot_dot_path_out_of_the_import_folder_is_refused() {
    let f = Fixture::new();
    let (attachments, errors) = f.run(attachment("up", "../elsewhere/secret.pdf".to_owned(), None));
    assert_eq!(attachments, 0);
    assert!(
        errors.join("\n").contains("outside the folder"),
        "{errors:?}"
    );
    assert_eq!(f.attachment_items(), 0);
}

#[test]
fn a_link_inside_the_import_folder_that_points_outside_is_refused() {
    let f = Fixture::new();
    let link = f.base.join("link");
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&f.outside, &link).is_ok();
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(&f.outside, &link).is_ok();
    #[cfg(not(any(unix, windows)))]
    let made = false;
    if !made {
        // no permission to make links on this machine
        return;
    }
    let (attachments, errors) = f.run(attachment("link", "link/secret.pdf".to_owned(), None));
    assert_eq!(attachments, 0);
    assert!(
        errors.join("\n").contains("links to a file outside"),
        "{errors:?}"
    );
    assert_eq!(f.attachment_items(), 0);
}

#[test]
fn network_and_device_paths_are_refused() {
    let f = Fixture::new();
    let (attachments, errors) = f.run(attachment("unc", "//server/share/x.pdf".to_owned(), None));
    assert_eq!(attachments, 0);
    assert!(
        errors.join("\n").contains("network and device paths"),
        "{errors:?}"
    );
    assert_eq!(f.attachment_items(), 0);
}

#[test]
fn missing_attachment_files_are_reported_not_fatal() {
    let f = Fixture::new();
    let (attachments, errors) = f.run_all(vec![
        attachment("PDF", "files/1/paper.pdf".to_owned(), Some("application/pdf")),
        ParsedAttachment {
            title: Some("Supplement".to_owned()),
            url: Some("https://example.org/supplement".to_owned()),
            path: None,
            content_type: None,
        },
    ]);
    // only the link was made; the file that is not there is reported
    assert_eq!(attachments, 1);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("attachment not found"), "{errors:?}");
    assert_eq!(f.attachment_items(), 1);
}
