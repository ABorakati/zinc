//! The app's local server and the browser-connector host write to the same library at the same
//! time: neither may lose a write or fail with "database is locked".
//!
//! The server runs in this process (`ConnectorServerHandle`, as the app starts it). The host runs
//! in a separate process, the way Chrome launches it: this test binary runs itself again with
//! `ZN_TEST_RUN_HOST=1`, and that child calls the host's own entry point (`run_host`, exactly
//! what `zotero-next-host` runs) over native-messaging frames on stdin/stdout.
//!
//! `harness = false` (see Cargo.toml) so `main` can pick the role before any test runs.

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    native::main();
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use serde_json::{Value, json};
    use zn_base::traits::SqlBackend;
    use zn_connector_host::frames::{encode_frame, read_frame};
    use zn_connector_host::host::{HostOptions, run_host};
    use zn_core::files::replace::decode_base64;
    use zn_core::update::manifest::encode_base64;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_services::{ConnectorServerConfig, ConnectorServerHandle};

    const CHILD_ENV: &str = "ZN_TEST_RUN_HOST";
    const TEST_NAME: &str = "host_and_server_write_the_same_library";
    /// Writes per side, as in the connector-host test this replaces.
    const N: usize = 25;
    /// Per request. A host request is a few SQLite writes; far longer than that means it hung.
    const CALL_TIMEOUT: Duration = Duration::from_secs(60);
    /// At stdin EOF the host may wait up to `DEFAULT_DRAIN_MS` (45 s) for in-flight extractions.
    const CLOSE_TIMEOUT: Duration = Duration::from_secs(180);
    const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

    pub fn main() {
        if std::env::var_os(CHILD_ENV).is_some() {
            let stdin = std::io::stdin();
            let code = match run_host(stdin.lock(), std::io::stdout(), HostOptions::default()) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("[host] fatal: {e}");
                    1
                }
            };
            std::process::exit(code);
        }

        let opts = parse_args(std::env::args().skip(1));
        if opts.list {
            // libtest `--list` prints nothing for tests excluded by `--ignored`.
            if !opts.ignored_only && opts.selects(TEST_NAME) {
                println!("{TEST_NAME}: test");
            }
            return;
        }
        let selected = !opts.ignored_only && opts.selects(TEST_NAME);
        let count = usize::from(selected);
        println!(
            "\nrunning {count} test{}",
            if count == 1 { "" } else { "s" }
        );
        if selected {
            print!("test {TEST_NAME} ... ");
            let _ = std::io::stdout().flush();
            // A panic unwinds through the guards (host child, server, temp dir) and then
            // fails the process with the panic message, as libtest would.
            let result = std::panic::catch_unwind(host_and_server_write_the_same_library);
            if let Err(e) = result {
                println!("FAILED");
                let msg = e
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| e.downcast_ref::<&str>().copied())
                    .unwrap_or("(non-string panic)");
                println!("\nfailures:\n\n---- {TEST_NAME} ----\n{msg}\n");
                println!("test result: FAILED. 0 passed; 1 failed; 0 ignored\n");
                std::process::exit(101);
            }
            println!("ok");
        }
        println!("\ntest result: ok. {count} passed; 0 failed; 0 ignored\n");
    }

    #[derive(Default)]
    struct Opts {
        list: bool,
        exact: bool,
        ignored_only: bool,
        filters: Vec<String>,
        skips: Vec<String>,
    }

    impl Opts {
        fn matches(&self, pat: &str, name: &str) -> bool {
            if self.exact {
                name == pat
            } else {
                name.contains(pat)
            }
        }

        fn selects(&self, name: &str) -> bool {
            (self.filters.is_empty() || self.filters.iter().any(|f| self.matches(f, name)))
                && !self.skips.iter().any(|s| self.matches(s, name))
        }
    }

    /// The libtest command line subset cargo and IDEs pass. Value-taking flags consume their
    /// value (`--flag value` or `--flag=value`) so it is never mistaken for a name filter;
    /// unknown flags are ignored.
    fn parse_args(args: impl Iterator<Item = String>) -> Opts {
        const WITH_VALUE: &[&str] = &[
            "--test-threads",
            "--format",
            "--color",
            "--logfile",
            "--shuffle-seed",
            "--skip",
            "-Z",
        ];
        let mut o = Opts::default();
        let mut args = args;
        while let Some(a) = args.next() {
            match a.as_str() {
                "--list" => o.list = true,
                "--exact" => o.exact = true,
                "--ignored" => o.ignored_only = true,
                "--include-ignored" => o.ignored_only = false,
                "--skip" => o.skips.extend(args.next()),
                // `--report-time` / `--ensure-time` take no space-separated value.
                "--report-time" | "--ensure-time" => {}
                f if WITH_VALUE.contains(&f) => {
                    args.next();
                }
                "--" => {}
                f if f.starts_with('-') => {
                    if let Some(v) = f.strip_prefix("--skip=") {
                        o.skips.push(v.to_owned());
                    }
                }
                _ => o.filters.push(a),
            }
        }
        o
    }

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir() -> TempDir {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zn-host-concurrency-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn count(db: &RusqliteBackend, sql: &str) -> i64 {
        let rows = db.query_rows(sql, &[]).unwrap();
        rows[0].at(0).and_then(|v| v.as_i64()).unwrap()
    }

    fn storage_dirs(dir: &Path) -> usize {
        std::fs::read_dir(dir.join("storage"))
            .map(|d| d.count())
            .unwrap_or(0)
    }

    /// A PDF-looking file of `size` bytes with a recognisable pattern.
    fn fake_pdf(size: usize) -> Vec<u8> {
        let head = b"%PDF-1.4\n";
        let mut b: Vec<u8> = (0..size).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        b[..head.len()].copy_from_slice(head);
        b
    }

    /// One HTTP/1.1 POST to the app's server; returns (status, body).
    fn http_post(port: u16, path: &str, body: &Value) -> (u16, String) {
        let body = serde_json::to_vec(body).unwrap();
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let mut s = TcpStream::connect_timeout(&addr, HTTP_CONNECT_TIMEOUT)
            .unwrap_or_else(|e| panic!("connect to the app server on port {port}: {e}"));
        s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        s.set_write_timeout(Some(Duration::from_secs(60))).unwrap();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             X-Zotero-Connector-API-Version: 3\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(&body).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw)
            .unwrap_or_else(|e| panic!("read the app server response to {path}: {e}"));
        let text = String::from_utf8_lossy(&raw).into_owned();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or_else(|| panic!("no HTTP status line in {text:?}"));
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_owned())
            .unwrap_or_default();
        (status, body)
    }

    /// The extension's side of the native-messaging protocol, talking to a host child process.
    struct Host {
        child: Arc<Mutex<Child>>,
        stdin: Option<ChildStdin>,
        stdout: ChildStdout,
        next_id: u64,
        /// When the watchdog kills the child if nothing has finished by then.
        deadline: Arc<Mutex<Instant>>,
        timed_out: Arc<AtomicBool>,
        stop_watchdog: Arc<AtomicBool>,
        watchdog: Option<std::thread::JoinHandle<()>>,
    }

    impl Host {
        fn spawn(db_path: &Path, app_port: u16) -> Self {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .env(CHILD_ENV, "1")
                .env("ZN_DB", db_path)
                .env("ZNH_APP_PORT", app_port.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn the host process");
            let stdin = child.stdin.take();
            let stdout = child.stdout.take().unwrap();
            let child = Arc::new(Mutex::new(child));
            let deadline = Arc::new(Mutex::new(Instant::now() + CALL_TIMEOUT));
            let timed_out = Arc::new(AtomicBool::new(false));
            let stop_watchdog = Arc::new(AtomicBool::new(false));
            // Killing the child closes its pipes, which unblocks a stuck read or write below.
            let watchdog = {
                let (child, deadline) = (child.clone(), deadline.clone());
                let (timed_out, stop) = (timed_out.clone(), stop_watchdog.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::SeqCst) {
                        if Instant::now() >= *deadline.lock().unwrap() {
                            timed_out.store(true, Ordering::SeqCst);
                            let _ = child.lock().unwrap().kill();
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                })
            };
            Self {
                child,
                stdin,
                stdout,
                next_id: 1,
                deadline,
                timed_out,
                stop_watchdog,
                watchdog: Some(watchdog),
            }
        }

        fn arm(&self, within: Duration) {
            *self.deadline.lock().unwrap() = Instant::now() + within;
        }

        fn hung(&self, what: &str) -> String {
            if self.timed_out.load(Ordering::SeqCst) {
                format!("the host process hung ({what}) and was killed by the watchdog")
            } else {
                what.to_owned()
            }
        }

        /// One connector request; returns (status, body text).
        fn call(
            &mut self,
            method: &str,
            query: Option<&str>,
            headers: &[(&str, &str)],
            body: Value,
        ) -> (u16, String) {
            let id = self.next_id;
            self.next_id += 1;
            let mut hdrs = BTreeMap::from([
                ("X-Zotero-Connector-API-Version".to_owned(), "3".to_owned()),
                ("X-Zotero-Version".to_owned(), "5.0.0".to_owned()),
            ]);
            for (k, v) in headers {
                hdrs.insert((*k).to_owned(), (*v).to_owned());
            }
            let msg = json!({ "t": "req", "id": id, "method": method, "http": "POST",
                              "query": query, "headers": hdrs, "body": body });
            self.arm(CALL_TIMEOUT);
            let frame_bytes = encode_frame(&msg).unwrap();
            let sent = {
                let stdin = self.stdin.as_mut().unwrap();
                stdin.write_all(&frame_bytes).and_then(|()| stdin.flush())
            };
            if let Err(e) = sent {
                panic!(
                    "{}",
                    self.hung(&format!("write request {id} ({method}) failed: {e}"))
                );
            }

            let mut status = 0u16;
            let mut want: Option<usize> = None;
            let mut chunks: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
            loop {
                if want.is_some_and(|n| chunks.len() == n) {
                    break;
                }
                let frame = match read_frame(&mut self.stdout) {
                    Ok(Some(f)) => f,
                    Ok(None) => panic!(
                        "{}",
                        self.hung(&format!("the host exited mid-request {id} ({method})"))
                    ),
                    Err(e) => panic!(
                        "{}",
                        self.hung(&format!(
                            "read a host frame for request {id} ({method}): {e}"
                        ))
                    ),
                };
                if frame.get("id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                match frame.get("t").and_then(Value::as_str) {
                    Some("res") => {
                        status = frame["status"].as_u64().unwrap() as u16;
                        want = Some(frame.get("n").and_then(Value::as_u64).unwrap_or(0) as usize);
                    }
                    Some("rc") => {
                        let data = decode_base64(frame["data"].as_str().unwrap()).unwrap();
                        chunks.insert(frame["seq"].as_u64().unwrap(), data);
                    }
                    _ => {}
                }
            }
            let bytes: Vec<u8> = chunks.into_values().flatten().collect();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }

        fn close(mut self) {
            drop(self.stdin.take());
            self.arm(CLOSE_TIMEOUT);
            // Poll rather than block in `wait()`, so the watchdog can take the lock to kill.
            let status = loop {
                let polled = self.child.lock().unwrap().try_wait();
                match polled {
                    Ok(Some(status)) => break status,
                    Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                    Err(e) => panic!("wait for the host process: {e}"),
                }
            };
            assert!(
                !self.timed_out.load(Ordering::SeqCst),
                "the host did not exit within {CLOSE_TIMEOUT:?} of stdin EOF and was killed"
            );
            assert!(status.success(), "host exited with {status}");
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            self.stop_watchdog.store(true, Ordering::SeqCst);
            drop(self.stdin.take());
            if let Ok(mut child) = self.child.lock() {
                if matches!(child.try_wait(), Ok(None)) {
                    let _ = child.kill();
                }
                let _ = child.wait();
            }
            if let Some(w) = self.watchdog.take() {
                let _ = w.join();
            }
        }
    }

    fn host_and_server_write_the_same_library() {
        let tmp = temp_dir();
        let db_path = tmp.0.join("library.sqlite");
        let db_str = db_path.to_str().unwrap().to_owned();
        drop(RusqliteBackend::open_library(&db_str).unwrap());

        // `ConnectorServerHandle` stops its thread on drop, so a panic below still releases the
        // database before `tmp` (declared first, dropped last) is removed.
        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: false,
            retry_preferred: false,
            db_path: Some(db_str.clone()),
        })
        .expect("start the app's local server");
        let port = server.port();
        let mut host = Host::spawn(&db_path, port);

        let server_writes = std::thread::spawn(move || {
            for i in 0..N {
                let (status, body) = http_post(
                    port,
                    "/connector/saveItems",
                    &json!({ "sessionID": format!("S{i}"),
                             "items": [{ "itemType": "book", "title": format!("Server book {i}") }] }),
                );
                assert_eq!(status, 201, "server write {i}: {body}");
            }
        });

        let host_writes = std::thread::spawn(move || {
            for i in 0..N {
                let id = format!("c{i}");
                let item = json!({
                    "id": id,
                    "itemType": "journalArticle",
                    "title": format!("Outcomes after liver transplantation {id}"),
                    "creators": [{ "firstName": "Jane", "lastName": "Smith", "creatorType": "author" }],
                    "date": "2023-11-02",
                    "DOI": format!("10.1136/bmj-{id}"),
                    "attachments": [{ "id": "a", "title": "PDF", "url": "https://x.test/a.pdf",
                                      "mimeType": "application/pdf", "parentItem": id }],
                });
                let save = json!({ "sessionID": format!("CC{i}"), "items": [item] });
                let (status, body) = host.call(
                    "saveItems",
                    None,
                    &[("Content-Type", "application/json")],
                    json!({ "kind": "text", "text": save.to_string() }),
                );
                assert_eq!(status, 201, "host write {i}: {body}");

                let meta = json!({ "id": "a", "url": "https://x.test/a.pdf", "contentType": "application/pdf",
                                   "parentItemID": id, "title": "PDF" })
                .to_string();
                let query = format!("sessionID=CC{i}");
                let (status, body) = host.call(
                    "saveAttachment",
                    Some(&query),
                    &[("Content-Type", "application/pdf"), ("X-Metadata", &meta)],
                    json!({ "kind": "b64", "data": encode_base64(&fake_pdf(20_000 + i)) }),
                );
                assert_eq!(status, 201, "host attachment {i}: {body}");
            }
            host.close();
        });

        let server_result = server_writes.join();
        let host_result = host_writes.join();
        server.stop();
        if let Err(e) = server_result {
            std::panic::resume_unwind(e);
        }
        if let Err(e) = host_result {
            std::panic::resume_unwind(e);
        }

        let db = RusqliteBackend::open_existing(&db_str).unwrap();
        let n = N as i64;
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM items WHERE title LIKE 'Server book %'"
            ),
            n
        );
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM items WHERE item_type = 'journalArticle'"
            ),
            n
        );
        assert_eq!(count(&db, "SELECT count(*) FROM attachments"), n);
        let check = db.query_rows("PRAGMA integrity_check", &[]).unwrap();
        assert_eq!(check[0].at(0).and_then(|v| v.as_str()), Some("ok"));
        assert!(
            db.query_rows("PRAGMA foreign_key_check", &[])
                .unwrap()
                .is_empty()
        );
        drop(db);
        assert_eq!(storage_dirs(&tmp.0), N);
    }
}
