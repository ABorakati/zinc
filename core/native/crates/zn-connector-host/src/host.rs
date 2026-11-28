//! Native-messaging framing loop and chunked upload buffer (`connector-host/src/host.ts`).
//!
//! Reads 4-byte LE length-prefixed JSON frames (`hello`, `up`, `drop`, `req`), enforces
//! 512 MiB per-upload and 1 GiB total held-upload caps, dispatches requests, and drains
//! in-flight `hayro` full-text extractions before closing the library on EOF.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zn_core::db::rusqlite_backend::RusqliteBackend;
use zn_core::files::replace::decode_base64;

use crate::api::DbSource;
use crate::dispatch::{
    handle_request, upload_ids_of, ExtractionTracker, HostEnv, WireRequest, HOST_VERSION,
    ZOTERO_VERSION_HEADER,
};
use crate::frames::{read_frame, response_frames, FrameError, FrameWriter};
use crate::reveal::{reveal_in_app, RevealOptions};
use crate::store::resolve_db_path;

pub const MAX_UPLOAD_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_HELD_UPLOAD_BYTES: usize = 1024 * 1024 * 1024;
const UPLOAD_TTL: Duration = Duration::from_secs(10 * 60);
const DEFAULT_DRAIN_MS: u64 = 45_000;

pub struct HostOptions {
    pub db_path: Option<Option<String>>,
    pub app_port: Option<u16>,
    pub drain_ms: Option<u64>,
    pub max_upload_bytes: Option<usize>,
    pub max_held_upload_bytes: Option<usize>,
    pub extractions: Option<Arc<ExtractionTracker>>,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            db_path: None,
            app_port: None,
            drain_ms: None,
            max_upload_bytes: None,
            max_held_upload_bytes: None,
            extractions: None,
        }
    }
}

fn resolve_app_port(opt: Option<u16>) -> u16 {
    if let Some(p) = opt {
        return p;
    }
    if let Ok(v) = std::env::var("ZNH_APP_PORT") {
        return v.parse::<u16>().unwrap_or(0);
    }
    if let Ok(v) = std::env::var("ZN_APP_PORT") {
        return v.parse::<u16>().unwrap_or(0);
    }
    if let Ok(v) = std::env::var("ZN_PORT") {
        if let Ok(p) = v.parse::<u16>()
            && p > 0
        {
            return p;
        }
    }
    23120
}

struct UploadBuffer {
    partial: HashMap<String, Vec<Vec<u8>>>,
    uploads: HashMap<String, Vec<u8>>,
    touched: HashMap<String, Instant>,
    sizes: HashMap<String, usize>,
    refused: HashSet<String>,
    held_total: usize,
    max_upload: usize,
    max_held: usize,
    last_sweep: Instant,
}

impl UploadBuffer {
    fn new(max_upload: usize, max_held: usize) -> Self {
        Self {
            partial: HashMap::new(),
            uploads: HashMap::new(),
            touched: HashMap::new(),
            sizes: HashMap::new(),
            refused: HashSet::new(),
            held_total: 0,
            max_upload,
            max_held,
            last_sweep: Instant::now(),
        }
    }

    fn forget(&mut self, uid: &str) {
        self.partial.remove(uid);
        self.uploads.remove(uid);
        self.touched.remove(uid);
        if let Some(sz) = self.sizes.remove(uid) {
            self.held_total = self.held_total.saturating_sub(sz);
        }
        self.refused.remove(uid);
    }

    fn sweep_if_due(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_sweep) < Duration::from_secs(60) {
            return;
        }
        self.last_sweep = now;
        let expired: Vec<String> = self
            .touched
            .iter()
            .filter_map(|(uid, at)| {
                (now.saturating_duration_since(*at) > UPLOAD_TTL).then(|| uid.clone())
            })
            .collect();
        for uid in expired {
            self.forget(&uid);
        }
    }

    fn push_chunk(&mut self, uid: &str, data_b64: &str, last: bool) {
        self.sweep_if_due();
        let now = Instant::now();
        if self.refused.contains(uid) {
            self.touched.insert(uid.to_owned(), now);
            return;
        }
        let Ok(piece) = decode_base64(data_b64) else {
            eprintln!("[host] upload {uid} dropped: invalid base64");
            self.forget(uid);
            self.refused.insert(uid.to_owned());
            self.touched.insert(uid.to_owned(), now);
            return;
        };
        let prev_size = self.sizes.get(uid).copied().unwrap_or(0);
        let new_size = prev_size.saturating_add(piece.len());
        let next_held = self.held_total.saturating_sub(prev_size).saturating_add(new_size);
        if new_size > self.max_upload || next_held > self.max_held {
            eprintln!("[host] upload {uid} dropped: over the size limit");
            self.forget(uid);
            self.refused.insert(uid.to_owned());
            self.touched.insert(uid.to_owned(), now);
            return;
        }

        self.held_total = next_held;
        self.sizes.insert(uid.to_owned(), new_size);
        self.touched.insert(uid.to_owned(), now);

        let list = self.partial.entry(uid.to_owned()).or_default();
        list.push(piece);
        if last {
            self.finalize(uid);
        }
    }

    fn finalize(&mut self, uid: &str) {
        if let Some(mut list) = self.partial.remove(uid) {
            let full = if list.len() == 1 {
                list.pop().unwrap_or_default()
            } else {
                let total: usize = list.iter().map(Vec::len).sum();
                let mut out = Vec::with_capacity(total);
                for chunk in list {
                    out.extend_from_slice(&chunk);
                }
                out
            };
            self.uploads.insert(uid.to_owned(), full);
        }
    }
}

fn fail_frames(id: &Value, status: u16, error: &str) -> Result<Vec<u8>, FrameError> {
    let mut headers = BTreeMap::new();
    headers.insert("Content-Type".to_owned(), "application/json".to_owned());
    headers.insert(
        "X-Zotero-Version".to_owned(),
        ZOTERO_VERSION_HEADER.to_owned(),
    );
    let body = serde_json::to_vec(&json!({ "error": error })).unwrap_or_else(|_| b"{}".to_vec());
    response_frames(id, status, &headers, &body)
}

fn json_val_uid(m: &Value) -> String {
    match m.get("uid") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

/// Run the native-messaging host loop until `reader` hits EOF.
pub fn run_host<R: Read, W: Write + Send>(
    mut reader: R,
    writer: W,
    opts: HostOptions,
) -> Result<(), FrameError> {
    let db_path = match opts.db_path {
        Some(explicit) => explicit,
        None => resolve_db_path(),
    };
    let app_port = resolve_app_port(opts.app_port);
    let max_upload = opts.max_upload_bytes.unwrap_or(MAX_UPLOAD_BYTES);
    let max_held = opts.max_held_upload_bytes.unwrap_or(MAX_HELD_UPLOAD_BYTES);
    let drain_ms = opts.drain_ms.unwrap_or(DEFAULT_DRAIN_MS);
    let tracker = opts.extractions.unwrap_or_else(ExtractionTracker::new);

    let mut db: Option<RusqliteBackend> = None;
    let frame_writer = FrameWriter::new(writer);
    let mut up_buf = UploadBuffer::new(max_upload, max_held);

    std::thread::scope(|scope| {
        loop {
            let msg = match read_frame(&mut reader) {
                Ok(Some(v)) => v,
                Ok(None) | Err(FrameError::UnexpectedEof) => break,
                Err(FrameError::Json(e)) => {
                    eprintln!("[host] invalid JSON frame: {e}");
                    continue;
                }
                Err(e) => {
                    eprintln!("[host] frame read error: {e}");
                    break;
                }
            };

            // Sweep stale uploads on every frame, not only when a chunk arrives.
            up_buf.sweep_if_due();
            let t = msg.get("t").and_then(Value::as_str).unwrap_or("");
            match t {
                "hello" => {
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let reply = json!({
                        "t": "hello",
                        "id": id,
                        "version": HOST_VERSION,
                        "db": db_path,
                        "pid": std::process::id(),
                        "proto": 2,
                    });
                    if let Err(e) = frame_writer.write_frame(&reply) {
                        eprintln!("[host] write failed: {e}");
                    }
                }
                "up" => {
                    let uid = json_val_uid(&msg);
                    let data = msg.get("data").and_then(Value::as_str).unwrap_or("");
                    let last = msg.get("last").and_then(Value::as_bool).unwrap_or(false);
                    up_buf.push_chunk(&uid, data, last);
                }
                "upload-begin" => {
                    let uid = json_val_uid(&msg);
                    up_buf.forget(&uid);
                    up_buf.touched.insert(uid, Instant::now());
                }
                "upload-chunk" => {
                    let uid = json_val_uid(&msg);
                    let data = msg.get("data").and_then(Value::as_str).unwrap_or("");
                    let last = msg.get("last").and_then(Value::as_bool).unwrap_or(false);
                    up_buf.push_chunk(&uid, data, last);
                }
                "upload-end" => {
                    let uid = json_val_uid(&msg);
                    up_buf.finalize(&uid);
                }
                "drop" | "upload-abort" => {
                    let uid = json_val_uid(&msg);
                    up_buf.forget(&uid);
                }
                "req" => {
                    let fallback_id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let req: WireRequest = match serde_json::from_value(msg) {
                        Ok(r) => r,
                        Err(e) => {
                            if let Ok(frames) = fail_frames(&fallback_id, 400, &e.to_string()) {
                                frame_writer.write_bytes(&frames);
                            }
                            continue;
                        }
                    };

                    // Run revealInApp concurrently so its launch wait doesn't stall other frames.
                    if req.method == "revealInApp" {
                        let fw = &frame_writer;
                        scope.spawn(move || {
                            let parsed: Value = match &req.body {
                                Some(crate::dispatch::WireBody::Text { text }) => {
                                    serde_json::from_str(text).unwrap_or(Value::Null)
                                }
                                _ => Value::Null,
                            };
                            let key = parsed
                                .get("key")
                                .and_then(Value::as_str)
                                .map(str::to_owned);
                            let open =
                                parsed.get("open").and_then(Value::as_bool) == Some(true);
                            let r = reveal_in_app(
                                app_port,
                                key.as_deref(),
                                RevealOptions {
                                    open,
                                    ..Default::default()
                                },
                            );
                            let mut hdrs = BTreeMap::new();
                            hdrs.insert("Content-Type".to_owned(), "application/json".to_owned());
                            hdrs.insert(
                                "X-Zotero-Version".to_owned(),
                                ZOTERO_VERSION_HEADER.to_owned(),
                            );
                            let body =
                                serde_json::to_vec(&r.body).unwrap_or_else(|_| b"{}".to_vec());
                            if let Ok(frames) = response_frames(&req.id, r.status, &hdrs, &body) {
                                fw.write_bytes(&frames);
                            }
                        });
                        continue;
                    }

                    struct LazyDb<'a> {
                        slot: &'a mut Option<RusqliteBackend>,
                        path: Option<&'a str>,
                    }
                    impl DbSource for LazyDb<'_> {
                        fn get_db(&mut self) -> Result<&RusqliteBackend, String> {
                            if self.slot.is_none() {
                                let Some(p) = self.path else {
                                    return Err(
                                        "Zinc library not found (set ZN_DB or open the app once)"
                                            .to_owned(),
                                    );
                                };
                                let opened = RusqliteBackend::open_library(p)
                                    .map_err(|e| format!("cannot open {p}: {e}"))?;
                                *self.slot = Some(opened);
                            }
                            Ok(self.slot.as_ref().unwrap())
                        }
                    }

                    let referenced = upload_ids_of(req.body.as_ref());
                    let db_path_ref = db_path.as_deref();
                    let mut lazy_db = LazyDb {
                        slot: &mut db,
                        path: db_path_ref,
                    };

                    let mut env = HostEnv {
                        db: &mut lazy_db,
                        db_path: db_path_ref,
                        app_port,
                        extractions: Some(Arc::clone(&tracker)),
                    };

                    let res = handle_request(&mut env, &req, &mut up_buf.uploads);
                    for uid in referenced {
                        up_buf.forget(&uid);
                    }
                    match response_frames(&req.id, res.status, &res.headers, &res.body) {
                        Ok(frames) => {
                            frame_writer.write_bytes(&frames);
                        }
                        Err(e) => {
                            eprintln!("[host] failed to encode response frames: {e}");
                            if let Ok(f) = fail_frames(&req.id, 500, &e.to_string()) {
                                frame_writer.write_bytes(&f);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    });

    let finished = tracker.wait_drain(Duration::from_millis(drain_ms));
    if finished {
        drop(db);
    } else {
        eprintln!(
            "[host] {} full-text extraction(s) still running at exit; the library is left open",
            tracker.active_count()
        );
        if let Some(d) = db.take() {
            std::mem::forget(d);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zn_core::update::manifest::encode_base64;

    use crate::frames::{encode_frame, FrameReader};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let id = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "zn-host-loop-{tag}-{}-{id}",
                std::process::id()
            ));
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

    fn run_frames(db_path: &str, msgs: &[Value], opts_over: impl FnOnce(&mut HostOptions)) -> Vec<Value> {
        let mut input = Vec::new();
        for m in msgs {
            input.extend_from_slice(&encode_frame(m).unwrap());
        }
        let mut output = Vec::new();
        let mut opts = HostOptions {
            db_path: Some(Some(db_path.to_owned())),
            app_port: Some(0),
            drain_ms: Some(200),
            ..Default::default()
        };
        opts_over(&mut opts);
        run_host(Cursor::new(input), &mut output, opts).unwrap();
        let mut fr = FrameReader::new();
        fr.push(&output).unwrap()
    }

    #[test]
    fn hello_handshake_and_ping_and_graceful_eof() {
        let tmp = TempDir::new("hello");
        let db = tmp.0.join("lib.sqlite");
        let db_str = db.to_string_lossy().into_owned();

        let out = run_frames(
            &db_str,
            &[
                json!({"t": "hello", "id": 0}),
                json!({"t": "req", "id": 1, "method": "ping", "http": "GET"}),
            ],
            |_| {},
        );
        assert_eq!(out.len(), 3); // hello, res, rc
        assert_eq!(out[0]["t"], "hello");
        assert_eq!(out[0]["proto"], 2);
        assert_eq!(out[0]["db"], db_str);
        assert_eq!(out[1]["t"], "res");
        assert_eq!(out[1]["status"], 200);
        assert!(!db.exists());
    }

    #[test]
    fn upload_caps_drop_oversized_and_excess_held_uploads() {
        let tmp = TempDir::new("caps");
        let db = tmp.0.join("lib.sqlite");
        let db_str = db.to_string_lossy().into_owned();
        RusqliteBackend::open_library(&db_str).unwrap();

        let payload_b64 = encode_base64(br#"{"kind":"library"}"#);
        let spaces_b64 = encode_base64(&vec![b' '; 60]);
        let sel = |uid: &str, id: u64| {
            json!({
                "t": "req",
                "id": id,
                "method": "api",
                "http": "POST",
                "path": "/api/ui/selection",
                "headers": { "Content-Type": "application/json" },
                "body": { "kind": "upload", "uid": uid }
            })
        };

        // Single upload over max_upload_bytes (multi-chunk) -> 400
        let out1 = run_frames(
            &db_str,
            &[
                json!({"t": "up", "uid": "u", "data": payload_b64}),
                json!({"t": "up", "uid": "u", "data": spaces_b64}),
                json!({"t": "up", "uid": "u", "data": spaces_b64, "last": true}),
                sel("u", 9),
            ],
            |o| o.max_upload_bytes = Some(100),
        );
        assert_eq!(out1.iter().find(|f| f["t"] == "res").unwrap()["status"], 400);

        // Two uploads exceeding max_held_upload_bytes: first stays (200), second dropped (400)
        let out2 = run_frames(
            &db_str,
            &[
                json!({"t": "up", "uid": "a", "data": payload_b64, "last": true}),
                json!({"t": "up", "uid": "b", "data": payload_b64, "last": true}),
                sel("b", 1),
                sel("a", 2),
            ],
            |o| o.max_held_upload_bytes = Some(br#"{"kind":"library"}"#.len() + 5),
        );
        let mut by_id = HashMap::new();
        for f in out2.iter().filter(|f| f["t"] == "res") {
            by_id.insert(f["id"].as_u64().unwrap(), f["status"].as_u64().unwrap());
        }
        assert_eq!(by_id.get(&1), Some(&400));
        assert_eq!(by_id.get(&2), Some(&200));
    }
}
