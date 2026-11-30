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
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

        // Minimal libtest-style command line: `--list`, and a name filter.
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().any(|a| a == "--list") {
            if !args.iter().any(|a| a == "--ignored") {
                println!("{TEST_NAME}: test");
            }
            return;
        }
        let exact = args.iter().any(|a| a == "--exact");
        let filters: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
        let selected = filters.is_empty()
            || filters.iter().any(|f| {
                if exact {
                    f.as_str() == TEST_NAME
                } else {
                    TEST_NAME.contains(f.as_str())
                }
            });
        println!("\nrunning {} test", usize::from(selected));
        if selected {
            host_and_server_write_the_same_library();
            println!("test {TEST_NAME} ... ok");
        }
        println!(
            "\ntest result: ok. {} passed; 0 failed\n",
            usize::from(selected)
        );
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
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             X-Zotero-Connector-API-Version: 3\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(&body).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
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
        child: Child,
        stdin: Option<ChildStdin>,
        stdout: ChildStdout,
        next_id: u64,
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
            Self {
                child,
                stdin,
                stdout,
                next_id: 1,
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
            let stdin = self.stdin.as_mut().unwrap();
            stdin.write_all(&encode_frame(&msg).unwrap()).unwrap();
            stdin.flush().unwrap();

            let mut status = 0u16;
            let mut want: Option<usize> = None;
            let mut chunks: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
            loop {
                if want.is_some_and(|n| chunks.len() == n) {
                    break;
                }
                let frame = read_frame(&mut self.stdout)
                    .expect("read a host frame")
                    .expect("the host exited mid-request");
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
            let status = self.child.wait().unwrap();
            assert!(status.success(), "host exited with {status}");
        }
    }

    fn host_and_server_write_the_same_library() {
        let tmp = temp_dir();
        let db_path = tmp.0.join("library.sqlite");
        let db_str = db_path.to_str().unwrap().to_owned();
        drop(RusqliteBackend::open_library(&db_str).unwrap());

        let mut server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: false,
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
                assert!(status < 300, "server write {i}: {status} {body}");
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
