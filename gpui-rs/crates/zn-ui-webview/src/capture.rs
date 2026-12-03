//! Saving a publisher PDF from the library sign-in tab.
//!
//! One lifecycle, driven by the embedded view's own callbacks:
//! 1. A page finishes loading: run [`FIND_PDF_LINK`] in it to read its `citation_pdf_url` tag.
//! 2. The app (`AppState::institutional_pdf_url`) validates the link and rewrites it for the proxy.
//! 3. A link on the page's own site is opened with a script-made `<a download>` click, which keeps
//!    the sign-in cookies and makes the browser download the file. Any other link is navigated to.
//! 4. The view's download callbacks write the file to a private folder we choose, never to a name
//!    or path the page suggests. The tab then reads it, checks it is a PDF, hands the bytes to the
//!    app and deletes the file.
//!
//! The callbacks run inside the native view and must not touch GPUI, so they only queue events
//! that the tab's timer drains.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use zn_ui_state::ToastKind;

/// Largest PDF read into memory (the app's own web downloads stop at the same size).
pub const MAX_PDF_BYTES: u64 = 64 * 1024 * 1024;
/// Downloads one tab may have running at once; further ones are cancelled.
const MAX_ACTIVE_DOWNLOADS: usize = 4;

/// Reads the page's `citation_pdf_url` tag, or the page's own address when the page is a PDF the
/// built-in viewer shows (so the download click can force a real download). The answer is
/// percent-encoded, so the native result needs no JSON unescaping; it is empty when neither applies.
pub const FIND_PDF_LINK: &str = r#"(function(){try{var m=document.querySelector('meta[name="citation_pdf_url" i]');var v=m&&m.getAttribute('content');if(v&&v.trim())return encodeURIComponent(new URL(v.trim(),document.baseURI).href);if((document.contentType||'').toLowerCase()==='application/pdf'||document.querySelector('embed[type="application/pdf"]'))return encodeURIComponent(location.href)}catch(e){}return''})()"#;

/// What the native view reported since the tab last looked.
#[derive(Debug, PartialEq, Eq)]
pub enum CaptureEvent {
    PageLoaded,
    /// The PDF link found in `page` (the address the page had when it was asked), if any.
    Link {
        page: Option<String>,
        link: Option<String>,
    },
    /// A download finished into `path`, a file this tab chose.
    Downloaded {
        url: String,
        path: PathBuf,
    },
    DownloadFailed,
}

/// Work the tab runs outside its own update.
pub enum CaptureJob {
    Toast(&'static str, ToastKind),
    Save { url: String, path: PathBuf },
}

#[derive(Default)]
struct Inner {
    events: Vec<CaptureEvent>,
    /// Downloads in flight: the address asked for and the file we chose for it.
    active: Vec<(String, PathBuf)>,
}

/// Event queue and download bookkeeping shared with the native view's callbacks.
///
/// Owns one folder per tab and process (the process id keeps two running Zinc windows apart),
/// removed when the tab closes. An existing folder is never deleted on creation.
pub struct Capture {
    dir: PathBuf,
    inner: Mutex<Inner>,
}

impl Capture {
    pub fn new(root: &Path, tab_id: &str) -> Self {
        let name: String = tab_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let dir = root.join(format!("{}-{name}", std::process::id()));
        Self {
            dir,
            inner: Mutex::default(),
        }
    }

    pub fn push(&self, event: CaptureEvent) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.events.push(event);
        }
    }

    pub fn take(&self) -> Vec<CaptureEvent> {
        self.inner
            .lock()
            .map(|mut inner| std::mem::take(&mut inner.events))
            .unwrap_or_default()
    }

    /// [`FIND_PDF_LINK`] ran in `page`; `raw` is the native result.
    pub fn page_checked(&self, page: Option<String>, raw: &str) {
        self.push(CaptureEvent::Link {
            page,
            link: decode_link(raw),
        });
    }

    /// A download starts. Always saves to a new file in this tab's folder (`path` holds the
    /// place the browser would have used and is replaced). Returns `false` to cancel: too many
    /// downloads, or the same address is already downloading (a finish that reports no file
    /// path could not tell the two apart).
    pub fn start_download(&self, url: &str, path: &mut PathBuf) -> bool {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        if inner.active.len() >= MAX_ACTIVE_DOWNLOADS
            || inner.active.iter().any(|(u, _)| u == url)
            || std::fs::create_dir_all(&self.dir).is_err()
        {
            return false;
        }
        let file = self
            .dir
            .join(format!("{}.pdf", NEXT.fetch_add(1, Ordering::Relaxed)));
        inner.active.push((url.to_owned(), file.clone()));
        *path = file;
        true
    }

    /// A download ended. `path` is the file the browser reports (Windows, Linux); it is paired
    /// with the file chosen at the start. Without one (macOS, or any failed download) the address
    /// is used, which is unambiguous because [`Self::start_download`] allows one per address.
    ///
    /// Known rare race: WebView2 registers the completion callback before it calls the started
    /// one, so a duplicate we cancel can report a pathless failure for the address of a download
    /// still running. That removes the running download's entry and shows "didn't finish"; the
    /// user presses Try again. Left as is on purpose.
    pub fn finish_download(&self, url: &str, path: Option<&Path>, ok: bool) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let found = match path {
            Some(path) => inner.active.iter().position(|(_, chosen)| chosen == path),
            None => inner.active.iter().position(|(u, _)| u == url),
        };
        let Some(i) = found else {
            return;
        };
        let (url, path) = inner.active.remove(i);
        if ok {
            inner.events.push(CaptureEvent::Downloaded { url, path });
        } else {
            let _ = std::fs::remove_file(&path);
            inner.events.push(CaptureEvent::DownloadFailed);
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Where the tab stands between page loads. Stops one link from being fetched twice.
#[derive(Default)]
pub struct Flow {
    /// The link last fetched and the page it was found on.
    requested: Option<(String, String)>,
    /// A downloaded file is being saved.
    pub saving: bool,
    /// The user pressed Try again and wants an answer even when nothing is found.
    pub manual: bool,
}

impl Flow {
    /// A page finished loading. Leaving the page a link came from allows that link again, for
    /// example after signing in. The same page loading again (a cancelled navigation) does not.
    pub fn page_loaded(&mut self, page: Option<&str>) {
        if self
            .requested
            .as_ref()
            .is_some_and(|(_, from)| Some(from.as_str()) != page)
        {
            self.requested = None;
        }
    }

    /// Whether `target`, found on `page`, should be fetched now.
    pub fn should_request(&mut self, target: &str, page: &str) -> bool {
        let key = (target.to_owned(), page.to_owned());
        if self.requested.as_ref() == Some(&key) {
            return false;
        }
        self.requested = Some(key);
        true
    }

    pub fn retry(&mut self) {
        self.requested = None;
        self.manual = true;
    }
}

/// Undo the percent-encoding of [`FIND_PDF_LINK`]'s native result (which may be JSON-quoted).
fn decode_link(raw: &str) -> Option<String> {
    let s = raw.trim().trim_matches('"');
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(s.get(i + 1..i + 3)?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok().filter(|u| !u.is_empty())
}

/// Whether two addresses share scheme, host and port. When unsure this says no, and the caller
/// navigates, which still works.
pub fn same_origin(a: &str, b: &str) -> bool {
    fn origin(url: &str) -> Option<String> {
        let (scheme, rest) = url.split_once("://")?;
        let authority = rest.split(['/', '?', '#']).next()?;
        Some(format!("{scheme}://{authority}").to_ascii_lowercase())
    }
    matches!((origin(a), origin(b)), (Some(a), Some(b)) if a == b)
}

/// Quote `s` as a JavaScript string, escaping everything except plain URL characters.
fn js_string(s: &str) -> String {
    let mut out = String::from("\"");
    for unit in s.encode_utf16() {
        match char::from_u32(unit.into()) {
            Some(c) if c.is_ascii_alphanumeric() || "-._~:/?#@!$&()*+,;=%[]".contains(c) => {
                out.push(c)
            }
            _ => out.push_str(&format!("\\u{unit:04x}")),
        }
    }
    out.push('"');
    out
}

/// Script that clicks a download link to `url` inside the current page.
pub fn download_script(url: &str) -> String {
    format!(
        "(function(u){{var a=document.createElement('a');a.href=u;a.download='';\
         a.style.display='none';(document.body||document.documentElement).appendChild(a);\
         a.click();a.remove()}})({})",
        js_string(url)
    )
}

/// Read a downloaded file, then delete it. Fails unless it is a PDF of at most `max_bytes`.
pub fn read_pdf(path: &Path, max_bytes: u64) -> Result<Vec<u8>, &'static str> {
    use std::io::Read;
    const UNREADABLE: &str = "Zinc couldn't read the downloaded file";
    let bytes = (|| {
        let file = std::fs::File::open(path).map_err(|_| UNREADABLE)?;
        // One byte past the limit shows the file is too big without reading all of it.
        let mut bytes = Vec::new();
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| UNREADABLE)?;
        if bytes.len() as u64 > max_bytes {
            return Err("That PDF is too large to add automatically");
        }
        Ok(bytes)
    })();
    let _ = std::fs::remove_file(path);
    match bytes {
        Ok(bytes) if bytes.starts_with(b"%PDF-") => Ok(bytes),
        Ok(_) => Err("That download wasn't a PDF, so Zinc didn't add it"),
        Err(message) => Err(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        std::env::temp_dir().join(format!(
            "zinc-capture-{name}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn decodes_the_pages_answer() {
        assert_eq!(
            decode_link("\"https%3A%2F%2Fx.org%2Fa.pdf%3Fid%3D1%26t%3D2\"").as_deref(),
            Some("https://x.org/a.pdf?id=1&t=2")
        );
        assert_eq!(decode_link("\"\""), None);
        assert_eq!(decode_link("null"), Some("null".to_owned())); // the app rejects it later
        assert_eq!(decode_link("%zz"), None);
        assert_eq!(decode_link("%C3%A9").as_deref(), Some("é"));

        let capture = Capture::new(Path::new("unused"), "t");
        capture.page_checked(Some("https://pub.org/a".into()), "\"\"");
        assert_eq!(
            capture.take(),
            vec![CaptureEvent::Link {
                page: Some("https://pub.org/a".into()),
                link: None
            }]
        );
    }

    #[test]
    fn compares_origins_loosely() {
        assert!(same_origin(
            "https://Pub.org/a?x#y",
            "https://pub.org/b.pdf"
        ));
        assert!(!same_origin("https://pub.org/a", "http://pub.org/a"));
        assert!(!same_origin("https://pub.org/a", "https://cdn.pub.org/a"));
        assert!(!same_origin("https://pub.org:8443/a", "https://pub.org/a"));
        assert!(!same_origin("about:blank", "https://pub.org/a"));
    }

    #[test]
    fn download_script_cannot_be_broken_out_of() {
        let script = download_script("https://x.org/a\");alert(1);(\"<é😀\\");
        assert!(script.ends_with("\")"), "{script}");
        // Only the one string literal reaches the call: the quote and backslash are escaped.
        let literal = script.rsplit_once("})(").unwrap().1;
        assert_eq!(literal.matches('"').count(), 2, "{literal}");
        assert!(
            literal.contains("\\u0022") && literal.contains("\\u005c"),
            "{literal}"
        );
        assert!(
            literal.contains("\\u00e9") && literal.contains("\\ud83d\\ude00"),
            "{literal}"
        );
    }

    #[test]
    fn downloads_go_to_files_we_choose() {
        let root = temp_root("start");
        let capture = Capture::new(&root, "library-pdf:1");
        let mut path = PathBuf::from("C:/Users/me/Downloads/evil.exe");
        assert!(capture.start_download("https://pub.org/a.pdf", &mut path));
        let dir = root.join(format!("{}-library-pdf_1", std::process::id()));
        assert_eq!(path.parent(), Some(dir.as_path()));
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("pdf"));

        // Another download never reuses the file, and one address cannot run twice.
        let mut second = PathBuf::new();
        assert!(capture.start_download("https://pub.org/b.pdf", &mut second));
        assert_ne!(path, second);
        assert!(!capture.start_download("https://pub.org/b.pdf", &mut PathBuf::new()));

        // Only a bounded number can run at once.
        for n in 0..MAX_ACTIVE_DOWNLOADS {
            let url = format!("https://pub.org/c{n}.pdf");
            let _ = capture.start_download(&url, &mut PathBuf::new());
        }
        assert!(!capture.start_download("https://pub.org/d.pdf", &mut PathBuf::new()));
        drop(capture);
        assert!(!dir.exists(), "closing the tab removes its folder");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_finished_download_is_paired_by_path_or_else_by_address() {
        let root = temp_root("finish");
        let capture = Capture::new(&root, "t");
        let mut a = PathBuf::new();
        let mut b = PathBuf::new();
        assert!(capture.start_download("https://pub.org/a.pdf", &mut a));
        assert!(capture.start_download("https://pub.org/b.pdf", &mut b));
        std::fs::write(&b, b"%PDF-1.7").unwrap();
        std::fs::write(&a, b"partial").unwrap();

        capture.finish_download("https://elsewhere.org/x", None, true); // not ours: ignored
        capture.finish_download("https://pub.org/x", Some(Path::new("/other/1.pdf")), true); // ditto
        // With a reported path the address is not consulted (it may differ after redirects).
        capture.finish_download("https://pub.org/redirected", Some(b.as_path()), true);
        // Without one (macOS, failures) the address pairs it.
        capture.finish_download("https://pub.org/a.pdf", None, false);
        assert_eq!(
            capture.take(),
            vec![
                CaptureEvent::Downloaded {
                    url: "https://pub.org/b.pdf".into(),
                    path: b.clone()
                },
                CaptureEvent::DownloadFailed,
            ]
        );
        assert!(
            b.exists() && !a.exists(),
            "a failed download leaves no file behind"
        );
        assert!(capture.take().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_only_real_pdfs_and_always_deletes() {
        let root = temp_root("read");
        std::fs::create_dir_all(&root).unwrap();
        let (pdf, html, big) = (root.join("a.pdf"), root.join("b.pdf"), root.join("c.pdf"));
        std::fs::write(&pdf, b"%PDF-1.4 body").unwrap();
        std::fs::write(&html, b"<html>Please sign in</html>").unwrap();
        std::fs::write(&big, b"%PDF-1.4 0123456789").unwrap();

        assert_eq!(read_pdf(&pdf, 100).unwrap(), b"%PDF-1.4 body");
        assert!(read_pdf(&html, 100).unwrap_err().contains("wasn't a PDF"));
        assert!(read_pdf(&big, 5).unwrap_err().contains("too large"));
        assert!(read_pdf(&root.join("missing.pdf"), 100).is_err());
        assert!(!pdf.exists() && !html.exists() && !big.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_link_is_fetched_once_per_page_until_the_page_changes() {
        let mut flow = Flow::default();
        let (pdf, article) = ("https://pub.org/a.pdf", "https://pub.org/article");
        assert!(flow.should_request(pdf, article));

        // The cancelled navigation reloads the same page: no second fetch.
        flow.page_loaded(Some(article));
        assert!(!flow.should_request(pdf, article));

        // Bounced to a sign-in page and back: fetch again.
        flow.page_loaded(Some("https://idp.edu/login"));
        flow.page_loaded(Some(article));
        assert!(flow.should_request(pdf, article));

        // Try again always fetches.
        assert!(!flow.should_request(pdf, article));
        flow.retry();
        assert!(flow.manual && flow.should_request(pdf, article));
    }
}
