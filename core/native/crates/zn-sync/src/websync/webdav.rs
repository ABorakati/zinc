//! Attachment files on a WebDAV server, in the layout Zotero uses.
//!
//! The server holds one folder, `zotero/`, with two files per attachment: `<KEY>.zip` (the files of
//! the attachment) and `<KEY>.prop` (modification time and MD5 of its main file). Zotero reads and
//! writes the same files (`chrome/content/zotero/xpcom/storage/webdav.js`), so both programs can
//! share a server. Item data never goes here: it syncs through zotero.org.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
use zn_base::util::base64::encode_base64;

use crate::websync::client::header_ci;

/// The folder Zotero keeps its files in, below the address the person enters.
const FOLDER: &str = "zotero";
/// Written, read back and deleted by [`WebDavStorage::check`]; the name Zotero uses.
const TEST_FILE: &str = "zotero-test-file.prop";
const MISSING_TEST_FILE: &str = "nonexistent.prop";

const REQUEST_TIMEOUT_MS: u64 = 30_000;
/// 5 minutes: the list of a large library has megabytes, and some servers take long to write it.
const LISTING_TIMEOUT_MS: u64 = 300_000;
/// 30 minutes.
const DOWNLOAD_TIMEOUT_MS: u64 = 1_800_000;
/// 10 minutes.
const MIN_UPLOAD_TIMEOUT_MS: u64 = 600_000;
/// The slowest connection an upload is given time for.
const SLOWEST_UPLOAD_BYTES_PER_MS: u64 = 25;

const PROPFIND_BODY: &[u8] =
    b"<propfind xmlns='DAV:'><prop><getcontentlength/></prop></propfind>";

/// What `<KEY>.prop` says about the main file of an attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileProperties {
    /// Milliseconds since 1970.
    pub mtime: i64,
    /// Lowercase MD5. Files written by very old versions of Zotero have none.
    pub md5: Option<String>,
}

/// Why [`WebDavStorage::check`] failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebDavCheckError {
    /// The address and the login work; only the `zotero` folder is missing, and
    /// [`WebDavStorage::create_folder`] can create it.
    #[error("the folder {0} does not exist yet")]
    FolderMissing(String),
    #[error("{0}")]
    Failed(String),
}

impl From<CoreError> for WebDavCheckError {
    fn from(error: CoreError) -> Self {
        Self::Failed(plain_message(&error))
    }
}

/// The message of an error of this module, without the "HTTP 401:" or "I/O error:" in front.
pub fn plain_message(error: &CoreError) -> String {
    match error {
        CoreError::Http { message, .. } => message.clone(),
        CoreError::Io(message)
        | CoreError::InvalidInput(message)
        | CoreError::Unsupported(message) => message.clone(),
        other => other.to_string(),
    }
}

/// A WebDAV server and the login for it.
#[derive(Clone)]
pub struct WebDavStorage {
    /// The `zotero` folder, with a slash at the end.
    root: String,
    authorization: String,
}

impl fmt::Debug for WebDavStorage {
    /// Leaves the login out, so it cannot reach a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebDavStorage")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// The address of the `zotero` folder for what the person typed. As in Zotero, `zotero/` is always
/// added, so that the same address means the same folder in both programs.
pub fn folder_address(address: &str) -> CoreResult<String> {
    let typed = address.trim();
    if typed.is_empty() {
        return Err(CoreError::InvalidInput(
            "enter the address of your WebDAV server".to_owned(),
        ));
    }
    let (scheme, rest) = typed.split_once("://").unwrap_or(("https", typed));
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err(CoreError::InvalidInput(
            "the WebDAV address must start with https:// or http://".to_owned(),
        ));
    }
    if rest.contains(['?', '#']) {
        return Err(CoreError::InvalidInput(
            "the WebDAV address must not contain ? or #".to_owned(),
        ));
    }
    let rest = rest.trim_end_matches('/');
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err(CoreError::InvalidInput(
            "the WebDAV address has no server name".to_owned(),
        ));
    }
    if host.contains('@') {
        return Err(CoreError::InvalidInput(
            "enter the user name and password in their own fields, not in the address".to_owned(),
        ));
    }
    let host = host.to_ascii_lowercase();
    let mut folder = format!("{scheme}://{host}/");
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        for byte in segment.bytes() {
            if is_uri_safe_path_byte(byte) {
                folder.push(char::from(byte));
            } else {
                folder.push_str(&format!("%{byte:02X}"));
            }
        }
        folder.push('/');
    }
    folder.push_str(FOLDER);
    folder.push('/');
    Ok(folder)
}

fn is_uri_safe_path_byte(byte: u8) -> bool {
    byte.is_ascii_graphic()
        && !matches!(
            byte,
            b'<' | b'>' | b'"' | b'\\' | b'^' | b'`' | b'{' | b'}' | b'|'
        )
}

impl WebDavStorage {
    pub fn new(address: &str, user: &str, password: &str) -> CoreResult<Self> {
        let root = folder_address(address)?;
        if user.trim().is_empty() || password.is_empty() {
            return Err(CoreError::InvalidInput(
                "enter the user name and password of your WebDAV server".to_owned(),
            ));
        }
        let login = encode_base64(format!("{}:{password}", user.trim()).as_bytes());
        Ok(Self {
            root,
            authorization: format!("Basic {login}"),
        })
    }

    /// The address of the `zotero` folder.
    pub fn folder(&self) -> &str {
        &self.root
    }

    fn send(
        &self,
        http: &dyn HttpBackend,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<Vec<u8>>,
        timeout_ms: u64,
    ) -> CoreResult<HttpResponse> {
        let mut all: BTreeMap<String, String> = headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        all.insert("Authorization".to_owned(), self.authorization.clone());
        http.send(HttpRequest {
            method: method.to_owned(),
            url: url.to_owned(),
            headers: all,
            body,
            timeout_ms: Some(timeout_ms),
        })
        .map_err(|e| match e {
            // The server answered, but the file is too large.
            CoreError::Unsupported(_) => e,
            _ => CoreError::Io(format!(
                "the WebDAV server could not be reached ({})",
                plain_message(&e)
            )),
        })
    }

    fn propfind(
        &self,
        http: &dyn HttpBackend,
        url: &str,
        depth: &str,
        timeout_ms: u64,
    ) -> CoreResult<HttpResponse> {
        self.send(
            http,
            "PROPFIND",
            url,
            &[("Depth", depth), ("Content-Type", "text/xml; charset=utf-8")],
            Some(PROPFIND_BODY.to_vec()),
            timeout_ms,
        )
    }

    fn get(&self, http: &dyn HttpBackend, name: &str, timeout_ms: u64) -> CoreResult<HttpResponse> {
        let url = format!("{}{name}", self.root);
        self.send(http, "GET", &url, &[("Cache-Control", "no-cache")], None, timeout_ms)
    }

    fn put(
        &self,
        http: &dyn HttpBackend,
        name: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> CoreResult<()> {
        let size = u64::try_from(body.len()).unwrap_or(u64::MAX);
        let timeout = MIN_UPLOAD_TIMEOUT_MS.max(size / SLOWEST_UPLOAD_BYTES_PER_MS);
        let url = format!("{}{name}", self.root);
        let headers = [("Content-Type", content_type)];
        let res = self.send(http, "PUT", &url, &headers, Some(body), timeout)?;
        match res.status {
            200 | 201 | 204 => Ok(()),
            _ => Err(refused("PUT", &res)),
        }
    }

    fn put_stream(
        &self,
        http: &dyn HttpBackend,
        name: &str,
        content_type: &str,
        body: &mut dyn std::io::Read,
        content_length: u64,
    ) -> CoreResult<()> {
        let timeout = MIN_UPLOAD_TIMEOUT_MS.max(content_length / SLOWEST_UPLOAD_BYTES_PER_MS);
        let url = format!("{}{name}", self.root);
        let mut all = BTreeMap::new();
        all.insert("Content-Type".to_owned(), content_type.to_owned());
        all.insert("Content-Length".to_owned(), content_length.to_string());
        all.insert("Authorization".to_owned(), self.authorization.clone());
        let res = http
            .send_stream(
                HttpRequest {
                    method: "PUT".to_owned(),
                    url,
                    headers: all,
                    body: None,
                    timeout_ms: Some(timeout),
                },
                body,
                content_length,
            )
            .map_err(|e| match e {
                CoreError::Unsupported(_) => e,
                _ => CoreError::Io(format!(
                    "the WebDAV server could not be reached ({})",
                    plain_message(&e)
                )),
            })?;
        match res.status {
            200 | 201 | 204 => Ok(()),
            _ => Err(refused("PUT", &res)),
        }
    }

    /// Deletes a file; one that is not there counts as deleted.
    fn delete(&self, http: &dyn HttpBackend, name: &str) -> CoreResult<()> {
        let url = format!("{}{name}", self.root);
        let res = self.send(http, "DELETE", &url, &[], None, REQUEST_TIMEOUT_MS)?;
        match res.status {
            200 | 204 | 404 => Ok(()),
            _ => Err(refused("DELETE", &res)),
        }
    }

    /// Checks that attachment files can be kept here: the login, the `zotero` folder, and writing,
    /// reading and deleting a small file in it. The same steps as Zotero's "Verify Server".
    pub fn check(&self, http: &dyn HttpBackend) -> Result<(), WebDavCheckError> {
        let folder = self.propfind(http, &self.root, "0", REQUEST_TIMEOUT_MS)?;
        match folder.status {
            207 => {}
            404 => {
                let parent = parent_of(&self.root);
                let res = self.propfind(http, parent, "0", REQUEST_TIMEOUT_MS)?;
                return Err(match res.status {
                    207 => WebDavCheckError::FolderMissing(self.root.clone()),
                    404 => WebDavCheckError::Failed(format!("the folder {parent} does not exist")),
                    _ => refused("PROPFIND", &res).into(),
                });
            }
            _ => return Err(refused("PROPFIND", &folder).into()),
        }

        let missing = self.get(http, MISSING_TEST_FILE, REQUEST_TIMEOUT_MS)?;
        if (200..300).contains(&missing.status) {
            return Err(WebDavCheckError::Failed(
                "the server reports files that do not exist as existing, so Zinc cannot tell which files it has"
                    .to_owned(),
            ));
        }
        if missing.status != 404 {
            return Err(refused("GET", &missing).into());
        }

        self.put(http, TEST_FILE, "text/xml", b" ".to_vec())?;
        let written = self.get(http, TEST_FILE, REQUEST_TIMEOUT_MS)?;
        match written.status {
            200 => {}
            404 => {
                return Err(WebDavCheckError::Failed(
                    "a file written to the server could not be read back".to_owned(),
                ));
            }
            _ => return Err(refused("GET", &written).into()),
        }
        self.delete(http, TEST_FILE)?;
        Ok(())
    }

    /// Creates the `zotero` folder.
    pub fn create_folder(&self, http: &dyn HttpBackend) -> CoreResult<()> {
        let res = self.send(http, "MKCOL", &self.root, &[], None, REQUEST_TIMEOUT_MS)?;
        match res.status {
            201 => Ok(()),
            _ => Err(refused("MKCOL", &res)),
        }
    }

    /// The attachments whose files are complete on the server: both `<KEY>.zip` and `<KEY>.prop`.
    pub fn stored_keys(&self, http: &dyn HttpBackend) -> CoreResult<HashSet<String>> {
        let res = self.propfind(http, &self.root, "1", LISTING_TIMEOUT_MS)?;
        match res.status {
            207 => Ok(keys_in_listing(&res.body)),
            404 => Err(CoreError::http(
                404,
                format!(
                    "the folder {} does not exist. Open Settings, then Sync, and test the WebDAV server",
                    self.root
                ),
            )),
            _ => Err(refused("PROPFIND", &res)),
        }
    }

    /// What the server says about an attachment's file, or `None` when it has none.
    pub fn properties(
        &self,
        http: &dyn HttpBackend,
        key: &str,
    ) -> CoreResult<Option<FileProperties>> {
        let res = self.get(http, &format!("{key}.prop"), REQUEST_TIMEOUT_MS)?;
        match res.status {
            200 => Ok(parse_properties(&String::from_utf8_lossy(&res.body))),
            // Apache's mod_speling answers 300 for a missing file with a similar name.
            300 | 404 => Ok(None),
            _ => Err(refused("GET", &res)),
        }
    }

    /// Whether the server has the zip archive of an attachment. Asks without downloading it.
    pub fn has_archive(&self, http: &dyn HttpBackend, key: &str) -> CoreResult<bool> {
        let url = format!("{}{key}.zip", self.root);
        let res = self.propfind(http, &url, "0", REQUEST_TIMEOUT_MS)?;
        match res.status {
            207 => Ok(true),
            300 | 404 => Ok(false),
            _ => Err(refused("PROPFIND", &res)),
        }
    }

    /// The zip archive with an attachment's files, or `None` when the server has none.
    pub fn download(&self, http: &dyn HttpBackend, key: &str) -> CoreResult<Option<Vec<u8>>> {
        let res = self.get(http, &format!("{key}.zip"), DOWNLOAD_TIMEOUT_MS)?;
        match res.status {
            200 => Ok(Some(res.body)),
            300 | 404 => Ok(None),
            _ => Err(refused("GET", &res)),
        }
    }

    /// Stores an attachment's files. The old `.prop` goes first and the new one comes last, so an
    /// upload that stops halfway never leaves a `.prop` that describes another archive.
    pub fn upload(
        &self,
        http: &dyn HttpBackend,
        key: &str,
        zip: Vec<u8>,
        properties: &FileProperties,
    ) -> CoreResult<()> {
        let prop = format!("{key}.prop");
        self.delete(http, &prop)?;
        self.put(http, &format!("{key}.zip"), "application/zip", zip)?;
        self.put(http, &prop, "text/xml", properties.to_xml().into_bytes())
    }

    /// Like [`Self::upload`], streaming the ZIP archive from `zip` (`zip_len` bytes) without
    /// buffering it in memory.
    pub fn upload_stream(
        &self,
        http: &dyn HttpBackend,
        key: &str,
        zip: &mut dyn std::io::Read,
        zip_len: u64,
        properties: &FileProperties,
    ) -> CoreResult<()> {
        let prop = format!("{key}.prop");
        self.delete(http, &prop)?;
        self.put_stream(http, &format!("{key}.zip"), "application/zip", zip, zip_len)?;
        self.put(http, &prop, "text/xml", properties.to_xml().into_bytes())
    }
}

impl FileProperties {
    fn to_xml(&self) -> String {
        format!(
            "<properties version=\"1\"><mtime>{}</mtime><hash>{}</hash></properties>",
            self.mtime,
            self.md5.as_deref().unwrap_or_default()
        )
    }
}

/// `https://host/dav/` for `https://host/dav/zotero/`.
fn parent_of(folder: &str) -> &str {
    let inner = folder.trim_end_matches('/');
    inner.rfind('/').map_or(folder, |slash| &inner[..=slash])
}

/// An answer that is not the one the request needs, in words the person can act on.
fn refused(method: &str, res: &HttpResponse) -> CoreError {
    let message = match res.status {
        401 => "the WebDAV server did not accept the user name or password".to_owned(),
        403 => "the WebDAV server does not allow this user to change files in the folder".to_owned(),
        413 => "the file is larger than the WebDAV server accepts".to_owned(),
        507 => "the WebDAV server has no space left".to_owned(),
        300..=399 => match header_ci(&res.headers, "location") {
            Some(to) => format!("the WebDAV server redirects to {to}; check the address"),
            None => "the WebDAV server redirects to another address; check the address".to_owned(),
        },
        200 | 405 | 501 if method == "PROPFIND" => {
            "there is no WebDAV server at this address".to_owned()
        }
        status => format!("the WebDAV server answered {status} to {method}"),
    };
    CoreError::http(res.status, message)
}

/// The text between `<name>` and `</name>`.
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = xml.split_once(&format!("<{name}>"))?;
    let (text, _) = rest.split_once(&format!("</{name}>"))?;
    Some(text.trim())
}

/// Reads a `.prop` file. One without a usable time counts as missing, as in Zotero, which deletes
/// it and uploads the file again.
fn parse_properties(text: &str) -> Option<FileProperties> {
    let digits = |s: &str, max: usize| {
        (!s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<i64>().ok())
            .flatten()
    };
    let mtime = match element(text, "mtime") {
        Some(ms) => digits(ms, 13)?,
        // Very old versions of Zotero wrote only the time, in seconds.
        None => digits(text.trim(), 10)?.checked_mul(1000)?,
    };
    let md5 = element(text, "hash")
        .filter(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase);
    Some(FileProperties { mtime, md5 })
}

fn ends_href(rest: &[u8]) -> bool {
    let i = rest
        .iter()
        .position(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .unwrap_or(rest.len());
    rest.get(i) == Some(&b'<')
}

/// The keys with both a `.zip` and a `.prop` in the answer to `PROPFIND` with `Depth: 1`. Servers
/// write the XML with different prefixes, but an attachment's address always ends in `/<KEY>.zip`
/// or `/<KEY>.prop`, and a key is eight digits or capital letters, which are never escaped.
fn keys_in_listing(body: &[u8]) -> HashSet<String> {
    const KEY_LEN: usize = 8;
    let mut parts: HashMap<&[u8], (bool, bool)> = HashMap::new();
    for (slash, _) in body.iter().enumerate().filter(|(_, b)| **b == b'/') {
        let rest = &body[slash + 1..];
        let Some((key, rest)) = rest.split_at_checked(KEY_LEN) else {
            break;
        };
        if !key.iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
            continue;
        }
        if let Some(after) = rest.strip_prefix(b".zip") {
            if ends_href(after) {
                parts.entry(key).or_default().0 = true;
            }
        } else if let Some(after) = rest.strip_prefix(b".prop") {
            if ends_href(after) {
                parts.entry(key).or_default().1 = true;
            }
        }
    }
    parts
        .into_iter()
        .filter(|(_, (zip, prop))| *zip && *prop)
        .map(|(key, _)| String::from_utf8_lossy(key).into_owned())
        .collect()
}

/// A WebDAV server in memory, for the tests of this module and of the file sync.
#[cfg(test)]
pub(crate) mod fake {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    pub(crate) const ADDRESS: &str = "https://dav.example/files/ada";
    pub(crate) const FOLDER_PATH: &str = "/files/ada/zotero/";

    pub(crate) struct FakeDav {
        /// Path to content.
        pub files: RefCell<BTreeMap<String, Vec<u8>>>,
        pub folders: RefCell<BTreeSet<String>>,
        /// `METHOD path` of every request.
        pub log: RefCell<Vec<String>>,
        /// Answers every request to this `METHOD path` with this status.
        pub refuse: RefCell<BTreeMap<String, u16>>,
    }

    impl FakeDav {
        pub fn new() -> Self {
            Self {
                files: RefCell::default(),
                folders: RefCell::new(BTreeSet::from([
                    "/files/ada/".to_owned(),
                    FOLDER_PATH.to_owned(),
                ])),
                log: RefCell::default(),
                refuse: RefCell::default(),
            }
        }

        pub fn storage() -> WebDavStorage {
            WebDavStorage::new(ADDRESS, "ada", "secret").unwrap()
        }

        pub fn file(&self, name: &str) -> Option<Vec<u8>> {
            self.files.borrow().get(&format!("{FOLDER_PATH}{name}")).cloned()
        }

        pub fn put_file(&self, name: &str, data: &[u8]) {
            self.files
                .borrow_mut()
                .insert(format!("{FOLDER_PATH}{name}"), data.to_vec());
        }

        fn listing(&self, path: &str, depth: &str) -> Vec<u8> {
            let mut hrefs = vec![path.to_owned()];
            if depth == "1" {
                hrefs.extend(
                    self.files
                        .borrow()
                        .keys()
                        .filter(|file| file.starts_with(path))
                        .cloned(),
                );
            }
            let responses: String = hrefs
                .iter()
                .map(|h| format!("<D:response><D:href>{h}</D:href></D:response>"))
                .collect();
            format!("<D:multistatus xmlns:D=\"DAV:\">{responses}</D:multistatus>").into_bytes()
        }
    }

    impl HttpBackend for FakeDav {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            let path = req
                .url
                .strip_prefix("https://dav.example")
                .expect("only the WebDAV server is asked")
                .to_owned();
            let line = format!("{} {path}", req.method);
            self.log.borrow_mut().push(line.clone());
            let mut body = Vec::new();
            let refused = self.refuse.borrow().get(&line).copied();
            let login = format!("Basic {}", encode_base64(b"ada:secret"));
            let status = if req.headers.get("Authorization") != Some(&login) {
                401
            } else if let Some(status) = refused {
                status
            } else {
                match req.method.as_str() {
                    "PROPFIND"
                        if self.folders.borrow().contains(&path)
                            || self.files.borrow().contains_key(&path) =>
                    {
                        body = self.listing(&path, &req.headers["Depth"]);
                        207
                    }
                    "GET" => match self.files.borrow().get(&path) {
                        Some(data) => {
                            body = data.clone();
                            200
                        }
                        None => 404,
                    },
                    "PUT" => {
                        self.files
                            .borrow_mut()
                            .insert(path, req.body.unwrap_or_default());
                        201
                    }
                    "DELETE" => match self.files.borrow_mut().remove(&path) {
                        Some(_) => 204,
                        None => 404,
                    },
                    "MKCOL" => {
                        self.folders.borrow_mut().insert(path);
                        201
                    }
                    _ => 404,
                }
            };
            Ok(HttpResponse {
                status,
                headers: BTreeMap::new(),
                body,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{ADDRESS, FakeDav};
    use super::*;

    #[test]
    fn the_folder_is_the_one_zotero_uses() {
        for (typed, folder) in [
            ("https://dav.example/files/ada", "https://dav.example/files/ada/zotero/"),
            (" https://dav.example/files/ada/ ", "https://dav.example/files/ada/zotero/"),
            ("https://dav.example/files/ada/zotero/", "https://dav.example/files/ada/zotero/zotero/"),
            ("https://dav.example/zotero", "https://dav.example/zotero/zotero/"),
            ("https://dav.example/myzotero", "https://dav.example/myzotero/zotero/"),
            ("dav.example:8443", "https://dav.example:8443/zotero/"),
            ("https://DAV.EXAMPLE:8443/files/ada", "https://dav.example:8443/files/ada/zotero/"),
            ("DAV.EXAMPLE/dav", "https://dav.example/dav/zotero/"),
            ("HTTP://nas.local/dav", "http://nas.local/dav/zotero/"),
            ("https://dav.example/Ada L/ü%20x", "https://dav.example/Ada%20L/%C3%BC%20x/zotero/"),
            ("https://dav.example/a<b>c\"d\\e^f`g{h}i|j/k%20l", "https://dav.example/a%3Cb%3Ec%22d%5Ce%5Ef%60g%7Bh%7Di%7Cj/k%20l/zotero/"),
        ] {
            assert_eq!(folder_address(typed).unwrap(), folder, "{typed}");
        }
        for typed in [
            "",
            "ftp://dav.example",
            "https://",
            "https:///files",
            "https://ada:secret@dav.example/",
            "https://dav.example/?a=b",
        ] {
            assert!(folder_address(typed).is_err(), "{typed}");
        }
    }

    #[test]
    fn a_login_is_needed_and_never_printed() {
        assert!(WebDavStorage::new(ADDRESS, " ", "secret").is_err());
        assert!(WebDavStorage::new(ADDRESS, "ada", "").is_err());
        let printed = format!("{:?}", FakeDav::storage());
        assert!(!printed.contains("Basic"), "{printed}");
        assert!(printed.contains(ADDRESS), "{printed}");
    }

    #[test]
    fn check_passes_and_leaves_nothing_behind() {
        let dav = FakeDav::new();
        FakeDav::storage().check(&dav).unwrap();
        assert!(dav.files.borrow().is_empty());
    }

    #[test]
    fn check_offers_to_create_only_the_zotero_folder() {
        let dav = FakeDav::new();
        let storage = FakeDav::storage();
        dav.folders.borrow_mut().remove(fake::FOLDER_PATH);
        assert_eq!(
            storage.check(&dav),
            Err(WebDavCheckError::FolderMissing(storage.folder().to_owned()))
        );
        storage.create_folder(&dav).unwrap();
        storage.check(&dav).unwrap();

        dav.folders.borrow_mut().clear();
        assert_eq!(
            storage.check(&dav),
            Err(WebDavCheckError::Failed(
                "the folder https://dav.example/files/ada/ does not exist".to_owned()
            ))
        );
    }

    #[test]
    fn check_names_what_is_wrong() {
        let dav = FakeDav::new();
        let wrong = WebDavStorage::new(ADDRESS, "ada", "guess").unwrap();
        let error = wrong.check(&dav).unwrap_err().to_string();
        assert!(error.contains("user name or password"), "{error}");

        for (request, status, words) in [
            ("PROPFIND /files/ada/zotero/", 405, "no WebDAV server"),
            ("PROPFIND /files/ada/zotero/", 301, "redirects"),
            ("GET /files/ada/zotero/nonexistent.prop", 200, "do not exist"),
            ("PUT /files/ada/zotero/zotero-test-file.prop", 403, "does not allow"),
            ("PUT /files/ada/zotero/zotero-test-file.prop", 507, "no space"),
            ("PUT /files/ada/zotero/zotero-test-file.prop", 405, "answered 405 to PUT"),
            ("GET /files/ada/zotero/zotero-test-file.prop", 404, "read back"),
        ] {
            dav.refuse.borrow_mut().clear();
            dav.refuse.borrow_mut().insert(request.to_owned(), status);
            let error = FakeDav::storage().check(&dav).unwrap_err().to_string();
            assert!(error.contains(words), "{request} {status}: {error}");
        }
    }

    #[test]
    fn upload_writes_what_zotero_reads_in_the_safe_order() {
        let dav = FakeDav::new();
        let storage = FakeDav::storage();
        let properties = FileProperties {
            mtime: 1_766_700_000_123,
            md5: Some("900150983cd24fb0d6963f7d28e17f72".to_owned()),
        };
        storage.upload(&dav, "ABCD2345", b"zip".to_vec(), &properties).unwrap();
        assert_eq!(
            *dav.log.borrow(),
            [
                "DELETE /files/ada/zotero/ABCD2345.prop",
                "PUT /files/ada/zotero/ABCD2345.zip",
                "PUT /files/ada/zotero/ABCD2345.prop",
            ]
        );
        assert_eq!(
            dav.file("ABCD2345.prop").unwrap(),
            b"<properties version=\"1\"><mtime>1766700000123</mtime><hash>900150983cd24fb0d6963f7d28e17f72</hash></properties>"
        );
        assert_eq!(storage.properties(&dav, "ABCD2345").unwrap(), Some(properties));
        assert_eq!(storage.download(&dav, "ABCD2345").unwrap().unwrap(), b"zip");
        assert_eq!(storage.properties(&dav, "MISSING1").unwrap(), None);
        assert_eq!(storage.download(&dav, "MISSING1").unwrap(), None);
    }

    #[test]
    fn a_large_upload_and_the_list_of_files_get_more_time() {
        struct Times(std::cell::RefCell<Vec<Option<u64>>>);
        impl HttpBackend for Times {
            fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
                self.0.borrow_mut().push(req.timeout_ms);
                let status = if req.method == "PUT" { 201 } else { 207 };
                Ok(HttpResponse { status, headers: BTreeMap::new(), body: Vec::new() })
            }
        }
        let http = Times(std::cell::RefCell::default());
        let storage = FakeDav::storage();
        storage.put(&http, "A.zip", "application/zip", vec![0; 1_000]).unwrap();
        storage.put(&http, "B.zip", "application/zip", vec![0; 20_000_000]).unwrap();
        storage.stored_keys(&http).unwrap();
        assert_eq!(*http.0.borrow(), [Some(600_000), Some(800_000), Some(300_000)]);
    }

    #[test]
    fn a_file_that_is_too_large_is_not_an_unreachable_server() {
        struct TooLarge;
        impl HttpBackend for TooLarge {
            fn send(&self, _: HttpRequest) -> CoreResult<HttpResponse> {
                Err(CoreError::Unsupported("the file is larger than 1024 MB".to_owned()))
            }
        }
        let error = FakeDav::storage().download(&TooLarge, "ABCD2345").unwrap_err();
        assert!(matches!(error, CoreError::Unsupported(_)));
        assert_eq!(plain_message(&error), "the file is larger than 1024 MB");
    }

    #[test]
    fn asking_for_an_archive_does_not_download_it() {
        let dav = FakeDav::new();
        dav.put_file("ABCD2345.zip", b"zip");
        let storage = FakeDav::storage();
        assert!(storage.has_archive(&dav, "ABCD2345").unwrap());
        assert!(!storage.has_archive(&dav, "MISSING1").unwrap());
        assert!(dav.log.borrow().iter().all(|line| line.starts_with("PROPFIND")));
        dav.refuse
            .borrow_mut()
            .insert("PROPFIND /files/ada/zotero/ABCD2345.zip".to_owned(), 500);
        assert!(storage.has_archive(&dav, "ABCD2345").is_err());
    }

    #[test]
    fn a_failed_upload_leaves_no_properties() {
        let dav = FakeDav::new();
        dav.put_file("ABCD2345.prop", b"<mtime>1</mtime>");
        dav.refuse
            .borrow_mut()
            .insert("PUT /files/ada/zotero/ABCD2345.zip".to_owned(), 507);
        let properties = FileProperties { mtime: 1, md5: None };
        let error = FakeDav::storage()
            .upload(&dav, "ABCD2345", Vec::new(), &properties)
            .unwrap_err();
        assert!(plain_message(&error).contains("no space"));
        assert_eq!(dav.file("ABCD2345.prop"), None);
    }

    #[test]
    fn properties_of_old_and_broken_files() {
        let time_only = |mtime| Some(FileProperties { mtime, md5: None });
        assert_eq!(parse_properties("1300000000\n"), time_only(1_300_000_000_000));
        assert_eq!(
            parse_properties("<properties version=\"1\"><mtime>5</mtime><hash>null</hash></properties>"),
            time_only(5)
        );
        for no_md5 in ["abc", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"] {
            let text = format!("<mtime>5</mtime><hash>{no_md5}</hash>");
            assert_eq!(parse_properties(&text), time_only(5), "{no_md5}");
        }
        for broken in ["", "<html>", "<mtime>-5</mtime>", "<mtime>12345678901234</mtime>", "12345678901"] {
            assert_eq!(parse_properties(broken), None, "{broken}");
        }
    }

    #[test]
    fn the_listing_counts_only_complete_attachments() {
        let dav = FakeDav::new();
        for name in [
            "BOTH2345.zip",
            "BOTH2345.prop",
            "ZIPONLY2.zip",
            "PROPONL2.prop",
            "lastsync.txt",
            "notakey.zip",
            "BACKUP23.zip.bak",
        ] {
            dav.put_file(name, b"x");
        }
        let keys = FakeDav::storage().stored_keys(&dav).unwrap();
        assert_eq!(keys, HashSet::from(["BOTH2345".to_owned()]));

        dav.folders.borrow_mut().clear();
        let error = FakeDav::storage().stored_keys(&dav).unwrap_err();
        assert!(plain_message(&error).contains("does not exist"));
    }

    #[test]
    fn listing_allows_whitespace_inside_href() {
        let xml = br#"<d:multistatus xmlns:d="DAV:">
            <d:response><d:href>
              /zotero/ABCD2345.zip
            </d:href></d:response>
            <d:response><d:href>	/zotero/ABCD2345.prop 
            </d:href></d:response>
            <d:response><d:href>/zotero/ONLYZIP2.zip </d:href></d:response>
            <d:response><d:href>/zotero/BADBAK23.zip.bak</d:href></d:response>
        </d:multistatus>"#;
        assert_eq!(keys_in_listing(xml), HashSet::from(["ABCD2345".to_owned()]));
    }
}
