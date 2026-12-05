//! Parity tests for `core/test/fulltext/stream-file.test.ts`: a download into a file that cannot be written
//! must fail with an error (never hang), and a normal download still works.

use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use zn_db::files::storage::NativeFs;

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn pdf_req() -> HttpReq {
    HttpReq {
        method: "get".into(),
        url: "https://a.example.test/x.pdf".into(),
        headers: BTreeMap::new(),
        body: None,
        ua: "default".into(),
        timeout_ms: 1500,
        follow_redirects: true,
        max_bytes: 0,
    }
}

fn ok_body(len: usize, fill: u8) -> impl Fn(&HttpRequest) -> CoreResult<HttpResponse> {
    move |_req: &HttpRequest| {
        let mut h = BTreeMap::new();
        h.insert("content-type".into(), "application/pdf".into());
        Ok(HttpResponse {
            status: 200,
            headers: h,
            body: vec![fill; len],
        })
    }
}

#[test]
fn a_write_error_rejects_with_an_io_error_and_leaves_the_target_alone() {
    let dir = TempDir::new("zn-ft-stream-err");
    // the target is a directory, so the file can never be written
    let target = dir.0.join("is-a-directory");
    std::fs::create_dir(&target).unwrap();
    let target_str = target.to_string_lossy().into_owned();

    // a lot of data (52 MB in the TS test; 8 MB is enough to fill every buffer here)
    let http = MockHttp(ok_body(8 * 1024 * 1024, 7));
    let clock = TestClock(1_000);
    let mut client = HttpClient::new();
    let started = std::time::Instant::now();
    let err = client
        .request(
            &pdf_req(),
            RequestCtx::file(&target_str),
            &http,
            &NativeFs,
            &clock,
        )
        .expect_err("writing into a directory must fail");
    assert_eq!(err.kind, OpErrKind::Io, "{err}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(6),
        "the failure was not prompt"
    );
    assert!(target.is_dir(), "the directory was clobbered");
}

#[test]
fn a_write_error_from_a_backend_that_refuses_is_reported_and_the_partial_file_is_removed() {
    struct RefusingFs {
        removed: RefCell<Vec<String>>,
    }
    impl FsBackend for RefusingFs {
        fn read_bytes(&self, _path: &str) -> CoreResult<Vec<u8>> {
            Err(CoreError::Io("unreadable".into()))
        }
        fn write_bytes(&self, _path: &str, _data: &[u8]) -> CoreResult<()> {
            Err(CoreError::Io("disk full".into()))
        }
        fn exists(&self, _path: &str) -> bool {
            false
        }
        fn remove_file(&self, path: &str) -> CoreResult<()> {
            self.removed.borrow_mut().push(path.to_owned());
            Ok(())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
            Ok(Vec::new())
        }
        fn file_size(&self, _path: &str) -> CoreResult<u64> {
            Ok(0)
        }
    }
    let fs = RefusingFs {
        removed: RefCell::new(Vec::new()),
    };
    let http = MockHttp(ok_body(100_000, 1));
    let mut client = HttpClient::new();
    let err = client
        .request(
            &pdf_req(),
            RequestCtx::file("/mem/slot/out.bin"),
            &http,
            &fs,
            &TestClock(1_000),
        )
        .unwrap_err();
    assert_eq!(err.kind, OpErrKind::Io);
    assert!(err.to_string().contains("disk full"), "{err}");
    assert_eq!(*fs.removed.borrow(), vec!["/mem/slot/out.bin".to_owned()]);
}

#[test]
fn a_normal_download_into_a_file_still_works() {
    let dir = TempDir::new("zn-ft-stream-ok");
    let target = dir.0.join("ok.bin");
    let target_str = target.to_string_lossy().into_owned();
    let http = MockHttp(ok_body(70_000, 1));
    let mut client = HttpClient::new();
    let raw = client
        .request(
            &pdf_req(),
            RequestCtx::file(&target_str),
            &http,
            &NativeFs,
            &TestClock(1_000),
        )
        .unwrap();
    assert_eq!(raw.status, 200);
    assert_eq!(raw.bytes, 70_000);
    assert_eq!(raw.path.as_deref(), Some(target_str.as_str()));
    assert!(raw.body.is_none());
    let written = std::fs::read(&target).unwrap();
    assert_eq!(written.len(), 70_000);
    assert!(written.iter().all(|b| *b == 1));
}
