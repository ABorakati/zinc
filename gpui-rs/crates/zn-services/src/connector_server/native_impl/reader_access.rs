//! Which local files the `/reader/*` routes may serve: only files of a library attachment.
//!
//! The request is matched against the library by its text before anything on disk is touched,
//! so a path that is not in the library (a key file, a `\\server\share` address) is never opened.
//! A network address is opened only when it is exactly the stored path of an attachment, or a
//! page resource next to such a saved page.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::json;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_base::types::ApiResponse;
use zn_db::db::attachments::resolve_stored_path_with_base;
use zn_db::files::storage::{configured_zotero_data_dir, db_file_of};

use super::{json_resp, like_literal};
use crate::api_routes::zotero_local_api::effective_attachment_base_dir;

/// What a saved web page loads from the folder it sits in. A linked page's folder can be any
/// folder of the person's, so nothing else is served from it.
const PAGE_RESOURCE_EXTENSIONS: &[&str] = &[
    "css", "png", "jpg", "jpeg", "gif", "svg", "webp", "avif", "ico", "woff", "woff2", "ttf",
    "otf", "mp3", "ogg", "mp4", "webm",
];

const PAGE_EXTENSIONS: &[&str] = &["html", "htm", "xhtml", "xht", "mhtml", "mht"];

/// Why a file is not served.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    NetworkPath,
    NotInLibrary,
    Missing,
}

impl Refusal {
    pub(super) fn response(self) -> ApiResponse {
        let (status, message) = match self {
            Self::NetworkPath => (403, "this network address is not a file of your library"),
            Self::NotInLibrary => (403, "this file is not part of your library"),
            Self::Missing => (404, "file not found"),
        };
        json_resp(status, &json!({ "error": message }))
    }
}

/// A `\\server\share` or `//server/share` path. Touching one makes Windows contact that server.
fn is_network_path(raw: &str) -> bool {
    let mut bytes = raw.bytes();
    matches!(
        (bytes.next(), bytes.next()),
        (Some(b'\\' | b'/'), Some(b'\\' | b'/'))
    )
}

/// `raw` with `/` separators and no `.` or empty segments, for comparing paths without touching
/// the disk. `None` for a network path or one with a segment that climbs.
fn lexical(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.contains('\0') || is_network_path(raw) {
        return None;
    }
    let unified = if cfg!(windows) {
        raw.replace('\\', "/")
    } else {
        raw.to_owned()
    };
    let mut out = String::with_capacity(unified.len());
    for (index, segment) in unified.split('/').enumerate() {
        match segment {
            "" | "." => {}
            // Windows drops trailing dots and spaces, so `.. ` climbs too.
            s if s.trim_end_matches(['.', ' ']).is_empty() => return None,
            s => {
                if index > 0 {
                    out.push('/');
                }
                out.push_str(s);
            }
        }
    }
    Some(out)
}

fn same_path(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// The folders that hold stored attachments as `<root>/<attachment key>/<file>`: Zinc's own and
/// Zotero's.
fn storage_roots(db_file: &str) -> Vec<PathBuf> {
    let mut roots = Vec::with_capacity(2);
    if let Some(parent) = Path::new(db_file).parent() {
        roots.push(parent.join("storage"));
    }
    let zotero = configured_zotero_data_dir(db_file, None).or_else(|| {
        static FOUND: LazyLock<String> =
            LazyLock::new(|| zn_sync::zotero_db::names::find_zotero_data_dir(None));
        (!FOUND.trim().is_empty()).then(|| FOUND.clone())
    });
    if let Some(dir) = zotero {
        roots.push(Path::new(&dir).join("storage"));
    }
    roots
}

/// The storage folder that holds `wanted` in the folder of one of this library's attachments.
fn storage_root_of(db: &dyn SqlBackend, db_path: Option<&str>, wanted: &str) -> Option<PathBuf> {
    storage_roots(db_file_of(db_path)?).into_iter().find(|root| {
        let Some(root) = lexical(&root.to_string_lossy()) else {
            return false;
        };
        let Some((head, rest)) = wanted.split_at_checked(root.len()) else {
            return false;
        };
        if !same_path(head, &root) {
            return false;
        }
        let Some((key, _file)) = rest.strip_prefix('/').and_then(|r| r.split_once('/')) else {
            return false;
        };
        db.query_rows(
            "SELECT 1 FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .is_ok_and(|rows| !rows.is_empty())
    })
}

fn has_extension(path: &str, list: &[&str]) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| list.iter().any(|known| e.eq_ignore_ascii_case(known)))
}

/// A network path as it is compared with the library: as written, apart from the separators and
/// the ASCII case, which Windows ignores. Nothing is resolved or dropped, so only the stored
/// path itself matches.
fn network_form(raw: &str) -> String {
    if cfg!(windows) {
        raw.replace('\\', "/").to_ascii_lowercase()
    } else {
        raw.to_owned()
    }
}

/// Whether the network path `raw` is the stored path of an attachment. Only the database is read.
fn is_stored_network_file(db: &dyn SqlBackend, db_path: Option<&str>, raw: &str) -> bool {
    let wanted = network_form(raw);
    let name = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    !name.is_empty()
        && any_attachment_path(db, db_path, format!("%{}", like_literal(name)), |stored| {
            network_form(stored) == wanted
        })
}

/// Whether `rel` is a page resource of a saved page the library has in the network folder
/// `base`. Only the database is read.
fn is_network_page_resource(
    db: &dyn SqlBackend,
    db_path: Option<&str>,
    base: &str,
    rel: &Path,
) -> bool {
    let rel = rel.to_string_lossy();
    let folder = network_form(base);
    let folder = folder.trim_end_matches('/');
    // `lexical` refuses a segment that climbs out of the folder
    lexical(&rel).is_some()
        && has_extension(&rel, PAGE_RESOURCE_EXTENSIONS)
        // every page extension has "ht" in it
        && any_attachment_path(db, db_path, "%ht%".to_owned(), |page| {
            is_network_path(page)
                && has_extension(page, PAGE_EXTENSIONS)
                && network_form(page)
                    .rsplit_once('/')
                    .is_some_and(|(dir, _)| dir == folder)
        })
}

/// Whether an attachment path matching the `LIKE` `pattern` resolves, as the app resolves it, to
/// a path that `accept` takes.
fn any_attachment_path(
    db: &dyn SqlBackend,
    db_path: Option<&str>,
    pattern: String,
    accept: impl Fn(&str) -> bool,
) -> bool {
    let Ok(rows) = db.query_rows(
        "SELECT COALESCE(a.path, json_extract(i.data, '$.path')) AS path
         FROM attachments a JOIN items i ON i.key = a.item_key
         WHERE COALESCE(a.path, json_extract(i.data, '$.path')) LIKE ? ESCAPE '\\'",
        &[SqlValue::Text(pattern)],
    ) else {
        return false;
    };
    if rows.is_empty() {
        return false;
    }
    let db_file = db_file_of(db_path);
    // `attachments:<relative>` paths: the app's folder, and the one Files & Storage names.
    let app_base = db_file
        .and_then(|f| Path::new(f).parent())
        .map(|p| p.join("attachments").to_string_lossy().into_owned());
    let set_base = effective_attachment_base_dir(db_file);
    rows.iter().filter_map(|row| row.get_str("path")).any(|stored| {
        [None, app_base.as_deref(), set_base.as_deref()]
            .into_iter()
            .filter_map(|base| resolve_stored_path_with_base(Some(stored), base))
            .any(|resolved| accept(&resolved))
    })
}

fn existing_file(file: &Path) -> Result<PathBuf, Refusal> {
    let canonical = std::fs::canonicalize(file).map_err(|_| Refusal::Missing)?;
    if canonical.is_file() {
        Ok(canonical)
    } else {
        Err(Refusal::Missing)
    }
}

/// The canonical `file`, which must still be inside `dir` once links are followed.
fn file_inside(file: &Path, dir: &Path) -> Result<PathBuf, Refusal> {
    let dir = std::fs::canonicalize(dir).map_err(|_| Refusal::Missing)?;
    let file = existing_file(file)?;
    if file.starts_with(&dir) {
        Ok(file)
    } else {
        Err(Refusal::NotInLibrary)
    }
}

/// The canonical file behind `raw`, when it is a file of an attachment in this library.
pub(super) fn attachment_file(
    db: &dyn SqlBackend,
    db_path: Option<&str>,
    raw: &str,
) -> Result<PathBuf, Refusal> {
    if is_network_path(raw) {
        if !is_stored_network_file(db, db_path, raw) {
            return Err(Refusal::NetworkPath);
        }
        return existing_file(Path::new(raw));
    }
    let wanted = lexical(raw).ok_or(Refusal::NotInLibrary)?;
    if let Some(root) = storage_root_of(db, db_path, &wanted) {
        return file_inside(Path::new(raw), &root);
    }
    let name = wanted.rsplit('/').next().unwrap_or(&wanted);
    let pattern = format!("%{}", like_literal(name));
    if any_attachment_path(db, db_path, pattern, |path| {
        lexical(path).is_some_and(|path| same_path(&path, &wanted))
    }) {
        existing_file(Path::new(raw))
    } else {
        Err(Refusal::NotInLibrary)
    }
}

/// The canonical file `base`/`rel` names: a file of a stored attachment's folder, or a page
/// resource next to a linked saved page. `rel` has no `..` and no root.
pub(super) fn attachment_asset(
    db: &dyn SqlBackend,
    db_path: Option<&str>,
    base: &str,
    rel: &Path,
) -> Result<PathBuf, Refusal> {
    let target = Path::new(base).join(rel);
    if is_network_path(base) {
        if !is_network_page_resource(db, db_path, base, rel) {
            return Err(Refusal::NetworkPath);
        }
        return file_inside(&target, Path::new(base));
    }
    let folder = lexical(base).ok_or(Refusal::NotInLibrary)?;
    let wanted = lexical(&target.to_string_lossy()).ok_or(Refusal::NotInLibrary)?;
    let allowed = storage_root_of(db, db_path, &wanted).is_some()
        || (has_extension(&wanted, PAGE_RESOURCE_EXTENSIONS)
            // every page extension has "ht" in it
            && any_attachment_path(db, db_path, "%ht%".to_owned(), |page| {
                lexical(page).is_some_and(|page| {
                    has_extension(&page, PAGE_EXTENSIONS)
                        && page
                            .rsplit_once('/')
                            .is_some_and(|(dir, _)| same_path(dir, &folder))
                })
            }));
    if !allowed {
        return Err(Refusal::NotInLibrary);
    }
    file_inside(&target, Path::new(base))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_db::db::items::{CreateItemOptions, create_item};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    /// A library whose attachments are linked to `paths`; none of them is touched.
    fn library(paths: &[&str]) -> RusqliteBackend {
        let db = RusqliteBackend::open_library(":memory:").expect("library");
        let input = json!({"itemType": "attachment", "title": "a", "linkMode": "linked_file"});
        for path in paths {
            let item = create_item(
                &db,
                input.as_object().expect("object"),
                None,
                CreateItemOptions::default(),
            )
            .expect("attachment");
            let key = item.data["key"].as_str().expect("key").to_owned();
            db.execute(
                "UPDATE attachments SET path = ? WHERE item_key = ?",
                &[SqlValue::Text((*path).to_owned()), SqlValue::Text(key)],
            )
            .expect("path");
        }
        db
    }

    #[test]
    fn a_network_address_is_allowed_only_as_the_library_stores_it() {
        let db = library(&["//nas/share/pages/page.html", "//nas/share/books/book.epub"]);
        assert!(is_stored_network_file(&db, None, "//nas/share/books/book.epub"));
        #[cfg(windows)]
        assert!(is_stored_network_file(&db, None, r"\\NAS\share\books\book.epub"));
        for other in [
            "//nas/share/books/other.epub",
            "//evil/share/books/book.epub",
            "//nas/share/books/../books/book.epub",
            "//./nas/share/books/book.epub",
        ] {
            assert_eq!(
                attachment_file(&db, None, other),
                Err(Refusal::NetworkPath),
                "{other}"
            );
        }

        let resource = |base: &str, rel: &str| is_network_page_resource(&db, None, base, Path::new(rel));
        assert!(resource("//nas/share/pages", "page_files/style.css"));
        assert!(resource("//nas/share/pages/", "logo.png"));
        for (base, rel) in [
            ("//nas/share/pages", "secret.txt"),
            ("//nas/share/pages", "../books/cover.png"),
            ("//nas/share/books", "cover.png"),
            ("//nas/share", "pages/logo.png"),
        ] {
            assert!(!resource(base, rel), "{base} {rel}");
            assert_eq!(
                attachment_asset(&db, None, base, Path::new(rel)),
                Err(Refusal::NetworkPath),
                "{base} {rel}"
            );
        }
    }
}
