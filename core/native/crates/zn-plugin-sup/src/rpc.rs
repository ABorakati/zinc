//! Pure-Rust zero-copy-style NDJSON JSON-RPC frame parser, response encoder,
//! and batch request/response correlator for Bun <-> `zhw` IPC.
//!
//! Mirrors the framing limits and wire shapes in
//! `plugin-host/src/protocol.ts`, `plugin-host/src/transport-wasmtime.ts`, and
//! `plugin-host-wasmtime/src/main.rs`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use std::collections::HashMap;
use zn_base::error::{CoreError, CoreResult};

/// Default per-plugin linear memory limit in MiB used to compute default max frame size.
pub const DEFAULT_MAX_MEMORY_MB: usize = 256;

/// Maximum prefix bytes kept when discarding an oversized frame so its `t` and `id`
/// can still be extracted for error correlation.
pub const FRAME_HEAD_BYTES: usize = 512;

/// Maximum accepted NDJSON line length in bytes for a given `max_memory_mb`.
///
/// Mirrors `max_frame_bytes` in `plugin-host-wasmtime/src/main.rs` and
/// `maxFrameBytes` in `plugin-host/src/transport-wasmtime.ts`.
pub const fn max_frame_bytes(max_memory_mb: usize) -> usize {
    (max_memory_mb.saturating_mul(1 << 20) / 3)
        .saturating_mul(4)
        .saturating_add(128 << 20)
}

/// Zero-copy borrowed frame slice produced from a single input chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BorrowedFrame<'a> {
    /// Complete line with trailing `\n` and optional `\r` stripped.
    Line(&'a [u8]),
    /// Complete line whose content exceeded the configured maximum length.
    TooLong { head: &'a [u8], byte_len: usize },
}

/// Result of parsing a single byte chunk without allocating per-line buffers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedChunk<'a> {
    pub frames: Vec<BorrowedFrame<'a>>,
    /// Unterminated trailing bytes after the final `\n` (empty if `chunk` ended on `\n`).
    pub remainder: &'a [u8],
}

/// Zero-copy-style NDJSON frame parser over a single byte chunk using the default
/// frame limit (`max_frame_bytes(DEFAULT_MAX_MEMORY_MB)`).
pub fn parse_ndjson_frames(chunk: &[u8]) -> ParsedChunk<'_> {
    parse_ndjson_frames_with_limit(chunk, max_frame_bytes(DEFAULT_MAX_MEMORY_MB))
}

/// Zero-copy-style NDJSON frame parser over a single byte chunk with an explicit
/// `max_bytes` per-line limit.
pub fn parse_ndjson_frames_with_limit(chunk: &[u8], max_bytes: usize) -> ParsedChunk<'_> {
    let mut frames = Vec::new();
    let mut start = 0usize;
    for (idx, &b) in chunk.iter().enumerate() {
        if b == b'\n' {
            let mut end = idx;
            if end > start && chunk[end - 1] == b'\r' {
                end -= 1;
            }
            let slice = &chunk[start..end];
            if slice.len() > max_bytes {
                let head_len = slice.len().min(FRAME_HEAD_BYTES);
                frames.push(BorrowedFrame::TooLong {
                    head: &slice[..head_len],
                    byte_len: slice.len(),
                });
            } else {
                frames.push(BorrowedFrame::Line(slice));
            }
            start = idx + 1;
        }
    }
    ParsedChunk {
        frames,
        remainder: &chunk[start..],
    }
}

/// Owned frame emitted by the streaming [`NdjsonFramer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FramedLine {
    /// Complete UTF-8 line (with `\r\n` / `\n` stripped).
    Line(String),
    /// Oversized line dropped without buffering beyond `FRAME_HEAD_BYTES`.
    TooLong { head: Vec<u8>, byte_len: usize },
}

/// Streaming NDJSON line framer that handles partial lines, `\r\n` across chunk
/// boundaries, split multi-byte UTF-8 sequences, and bounded-memory oversized
/// frame skipping.
#[derive(Debug, Clone)]
pub struct NdjsonFramer {
    max_frame_bytes: usize,
    buf: Vec<u8>,
    oversized: Option<(Vec<u8>, usize)>,
}

impl Default for NdjsonFramer {
    fn default() -> Self {
        Self::new(max_frame_bytes(DEFAULT_MAX_MEMORY_MB))
    }
}

impl NdjsonFramer {
    pub fn new(max_frame_bytes: usize) -> Self {
        Self {
            max_frame_bytes,
            buf: Vec::new(),
            oversized: None,
        }
    }

    pub fn max_frame_bytes(&self) -> usize {
        self.max_frame_bytes
    }

    pub fn pending_bytes(&self) -> usize {
        match &self.oversized {
            Some((_, len)) => *len,
            None => self.buf.len(),
        }
    }

    pub fn is_oversized(&self) -> bool {
        self.oversized.is_some()
    }

    /// Feeds raw bytes into the framer and returns all complete frames discovered.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<FramedLine> {
        let mut out = Vec::new();
        let mut start = 0usize;

        while start < chunk.len() {
            let rest = &chunk[start..];
            let nl_rel = rest.iter().position(|&b| b == b'\n');
            let seg = match nl_rel {
                Some(pos) => &rest[..pos],
                None => rest,
            };
            let has_nl = nl_rel.is_some();

            if let Some((ref mut head, ref mut byte_len)) = self.oversized {
                let effective_seg = if has_nl && seg.last() == Some(&b'\r') {
                    &seg[..seg.len() - 1]
                } else {
                    seg
                };
                if head.len() < FRAME_HEAD_BYTES {
                    let take = (FRAME_HEAD_BYTES - head.len()).min(effective_seg.len());
                    head.extend_from_slice(&effective_seg[..take]);
                }
                *byte_len = byte_len.saturating_add(effective_seg.len());
                if has_nl {
                    let (head, byte_len) = self.oversized.take().unwrap();
                    out.push(FramedLine::TooLong { head, byte_len });
                }
            } else if has_nl {
                let (trim_buf_cr, seg_trimmed) = if seg.is_empty() {
                    (self.buf.last() == Some(&b'\r'), seg)
                } else if seg.last() == Some(&b'\r') {
                    (false, &seg[..seg.len() - 1])
                } else {
                    (false, seg)
                };
                if trim_buf_cr {
                    self.buf.pop();
                }
                let total_len = self.buf.len().saturating_add(seg_trimmed.len());
                if total_len > self.max_frame_bytes {
                    let mut head = Vec::with_capacity(total_len.min(FRAME_HEAD_BYTES));
                    let from_buf = self.buf.len().min(FRAME_HEAD_BYTES);
                    head.extend_from_slice(&self.buf[..from_buf]);
                    if head.len() < FRAME_HEAD_BYTES {
                        let from_seg = (FRAME_HEAD_BYTES - head.len()).min(seg_trimmed.len());
                        head.extend_from_slice(&seg_trimmed[..from_seg]);
                    }
                    self.buf.clear();
                    out.push(FramedLine::TooLong {
                        head,
                        byte_len: total_len,
                    });
                } else if self.buf.is_empty() {
                    out.push(FramedLine::Line(bytes_to_string_lossy(seg_trimmed)));
                } else {
                    self.buf.extend_from_slice(seg_trimmed);
                    let owned = std::mem::take(&mut self.buf);
                    out.push(FramedLine::Line(into_string_lossy(owned)));
                }
            } else {
                // No newline in the remaining bytes of this chunk.
                // Allow a single extra trailing `\r` in case `\n` arrives in the next chunk.
                let trailing_cr = seg.last() == Some(&b'\r');
                let total_len = self.buf.len().saturating_add(seg.len());
                let soft_limit = self.max_frame_bytes.saturating_add(usize::from(trailing_cr));
                if total_len > soft_limit {
                    let mut head = Vec::with_capacity(total_len.min(FRAME_HEAD_BYTES));
                    let from_buf = self.buf.len().min(FRAME_HEAD_BYTES);
                    head.extend_from_slice(&self.buf[..from_buf]);
                    if head.len() < FRAME_HEAD_BYTES {
                        let from_seg = (FRAME_HEAD_BYTES - head.len()).min(seg.len());
                        head.extend_from_slice(&seg[..from_seg]);
                    }
                    self.buf.clear();
                    self.oversized = Some((head, total_len));
                } else {
                    self.buf.extend_from_slice(seg);
                }
            }

            match nl_rel {
                Some(pos) => start += pos + 1,
                None => break,
            }
        }

        out
    }

    /// Flushes any trailing unterminated frame at EOF.
    pub fn finish(&mut self) -> Option<FramedLine> {
        if let Some((head, byte_len)) = self.oversized.take() {
            return Some(FramedLine::TooLong { head, byte_len });
        }
        if self.buf.is_empty() {
            return None;
        }
        if self.buf.last() == Some(&b'\r') {
            self.buf.pop();
        }
        if self.buf.len() > self.max_frame_bytes {
            let byte_len = self.buf.len();
            let head = self.buf[..byte_len.min(FRAME_HEAD_BYTES)].to_vec();
            self.buf.clear();
            return Some(FramedLine::TooLong { head, byte_len });
        }
        let owned = std::mem::take(&mut self.buf);
        Some(FramedLine::Line(into_string_lossy(owned)))
    }
}

fn into_string_lossy(buf: Vec<u8>) -> String {
    String::from_utf8(buf)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn bytes_to_string_lossy(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Extracts the top-level `"t"` and `"id"` members from the leading bytes of a
/// truncated/oversized NDJSON frame.
///
/// This is a small JSON-aware scan: only members of the outermost object are
/// considered, string contents and nested objects/arrays are skipped, so a
/// payload such as `{"args":"\"id\":7","t":"call","id":9}` yields id 9.
/// Truncation is tolerated: whatever was read before the cut is returned.
pub fn extract_frame_head(head: &[u8]) -> (String, Option<u64>) {
    let mut t = String::new();
    let mut id = None;
    let mut i = skip_ws(head, 0);
    if head.get(i) != Some(&b'{') {
        return (t, id);
    }
    i += 1;
    loop {
        i = skip_ws(head, i);
        if head.get(i) == Some(&b',') {
            i = skip_ws(head, i + 1);
        }
        if head.get(i) != Some(&b'"') {
            break;
        }
        let Some((key, after_key)) = scan_json_string(head, i) else {
            break;
        };
        i = skip_ws(head, after_key);
        if head.get(i) != Some(&b':') {
            break;
        }
        i = skip_ws(head, i + 1);
        match head.get(i) {
            Some(&b'"') => {
                let Some((val, after)) = scan_json_string(head, i) else {
                    break;
                };
                if key == b"t" && t.is_empty() {
                    t = String::from_utf8_lossy(val).into_owned();
                }
                i = after;
            }
            Some(&b'{') | Some(&b'[') => match skip_json_container(head, i) {
                Some(after) => i = after,
                None => break,
            },
            Some(_) => {
                let start = i;
                while i < head.len() && !matches!(head[i], b',' | b'}' | b']') {
                    i += 1;
                }
                // A number cut off by the end of the buffer may be incomplete.
                if i >= head.len() {
                    break;
                }
                if key == b"id" && id.is_none() {
                    let tok = String::from_utf8_lossy(&head[start..i]);
                    id = tok.trim().parse::<u64>().ok();
                }
            }
            None => break,
        }
    }
    (t, id)
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Scans a JSON string starting at the opening quote at `start`. Returns the raw
/// (still escaped) contents and the index just past the closing quote.
fn scan_json_string(b: &[u8], start: usize) -> Option<(&[u8], usize)> {
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some((&b[start + 1..i], i + 1)),
            _ => i += 1,
        }
    }
    None
}

/// Skips a nested object/array starting at `start`; returns the index past its end.
fn skip_json_container(b: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b'"' => {
                let (_, after) = scan_json_string(b, i)?;
                i = after;
                continue;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

// ---------------------------------------------------------------------------
// Wire error/result types and response encoding
// ---------------------------------------------------------------------------

/// Wire error matching `WireError` in `plugin-host/src/protocol.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WireError {
    Wit {
        payload: Value,
    },
    Trap {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        stack: Option<String>,
    },
    Timeout {
        ms: u64,
        phase: String,
    },
    NoSuchExport {
        iface: String,
        #[serde(rename = "fn")]
        func: String,
    },
    NotLoaded {
        plugin: String,
    },
    Disabled {
        plugin: String,
        reason: String,
    },
    Reentrant {
        plugin: String,
        message: String,
    },
    HostRestarting,
    Internal {
        message: String,
    },
}

/// Wire result matching `{ ok: true, value } | { ok: false, error }` in `protocol.ts`.
#[derive(Debug, Clone, PartialEq)]
pub enum WireResult {
    Ok(Value),
    Err(WireError),
}

impl Serialize for WireResult {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct OkShape<'a> {
            ok: bool,
            value: &'a Value,
        }
        #[derive(Serialize)]
        struct ErrShape<'a> {
            ok: bool,
            error: &'a WireError,
        }
        match self {
            Self::Ok(value) => OkShape { ok: true, value }.serialize(serializer),
            Self::Err(error) => ErrShape { ok: false, error }.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for WireResult {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct RawWireResult {
            ok: bool,
            #[serde(default)]
            value: Value,
            #[serde(default)]
            error: Option<WireError>,
        }
        let raw = RawWireResult::deserialize(deserializer)?;
        if raw.ok {
            Ok(Self::Ok(raw.value))
        } else {
            let err = raw.error.unwrap_or_else(|| WireError::Internal {
                message: "missing error payload in WireResult".to_string(),
            });
            Ok(Self::Err(err))
        }
    }
}

/// Encodes a standard `{"t":"reply","id":<id>,"result":...}\n` NDJSON frame.
pub fn encode_rpc_response(id: u64, result: &WireResult) -> CoreResult<String> {
    encode_rpc_message("reply", Some(id), result)
}

/// Encodes a typed response frame (`"reply"`, `"import-reply"`, `"call-reply"`) as NDJSON.
pub fn encode_rpc_message(
    msg_type: &str,
    id: Option<u64>,
    result: &WireResult,
) -> CoreResult<String> {
    if msg_type.is_empty() {
        return Err(CoreError::InvalidInput("rpc message type cannot be empty".into()));
    }
    let val = match id {
        Some(id) => json!({ "t": msg_type, "id": id, "result": result }),
        None => json!({ "t": msg_type, "result": result }),
    };
    let mut line = serde_json::to_string(&val)?;
    line.push('\n');
    Ok(line)
}

/// Convenience helper for encoding a successful `"reply"` NDJSON frame.
pub fn encode_rpc_ok(id: u64, value: Value) -> CoreResult<String> {
    encode_rpc_response(id, &WireResult::Ok(value))
}

/// Convenience helper for encoding a failed `"reply"` NDJSON frame.
pub fn encode_rpc_error(id: u64, error: WireError) -> CoreResult<String> {
    encode_rpc_response(id, &WireResult::Err(error))
}

/// Builds an oversized-frame refusal NDJSON response if the frame head carries a
/// request type (`call`, `load`, `unload`, `stats`, `import-reply`) and an `id`.
pub fn build_refusal_response(head: &[u8]) -> Option<String> {
    let (t, id) = extract_frame_head(head);
    let id = id?;
    let err = WireResult::Err(WireError::Internal {
        message: "the message was larger than the plugin host accepts".to_string(),
    });
    match t.as_str() {
        "call" | "load" | "unload" | "stats" => encode_rpc_message("reply", Some(id), &err).ok(),
        "import" => encode_rpc_message("import-reply", Some(id), &err).ok(),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Batch request/response correlation and dispatcher
// ---------------------------------------------------------------------------

/// Metadata stored for an in-flight outbound IPC request awaiting correlation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRequest {
    pub id: u64,
    pub msg_type: String,
    pub plugin: String,
    pub phase: String,
}

/// A response matched to a previously registered in-flight request.
#[derive(Debug, Clone, PartialEq)]
pub struct CorrelatedResponse {
    pub request: PendingRequest,
    pub response_type: String,
    pub result: WireResult,
}

/// A response whose `id` had no matching in-flight request.
#[derive(Debug, Clone, PartialEq)]
pub struct OrphanResponse {
    pub id: u64,
    pub response_type: String,
    pub result: WireResult,
}

/// Inbound IPC request requiring a correlated reply.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcRequest {
    pub id: u64,
    pub msg_type: String,
    pub payload: Value,
}

impl RpcRequest {
    /// Reply message type corresponding to this request (`"import-reply"` for
    /// `"import"`, `"reply"` for `"call"|"load"|"unload"|"stats"`).
    pub fn reply_type(&self) -> &'static str {
        if self.msg_type == "import" {
            "import-reply"
        } else {
            "reply"
        }
    }
}

/// Inbound one-way IPC notification (no `id`-correlated reply expected).
#[derive(Debug, Clone, PartialEq)]
pub struct RpcNotification {
    pub msg_type: String,
    pub payload: Value,
}

/// Malformed NDJSON line encountered during batch dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MalformedFrame {
    pub raw_line: String,
    pub error: String,
}

/// Reply frame types that may settle a pending request of `msg_type`.
pub fn expected_reply_types(msg_type: &str) -> &'static [&'static str] {
    match msg_type {
        "import" => &["import-reply"],
        "call" => &["reply", "call-reply"],
        _ => &["reply"],
    }
}

/// Correlates outbound request IDs with inbound `"reply"` / `"import-reply"` / `"call-reply"` frames.
#[derive(Debug, Clone)]
pub struct RpcBatchCorrelator {
    next_id: u64,
    pending: HashMap<u64, PendingRequest>,
}

impl Default for RpcBatchCorrelator {
    fn default() -> Self {
        Self::new()
    }
}

impl RpcBatchCorrelator {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            pending: HashMap::new(),
        }
    }

    /// Allocates the next monotonic request ID and registers it in the pending table.
    pub fn allocate(
        &mut self,
        msg_type: impl Into<String>,
        plugin: impl Into<String>,
        phase: impl Into<String>,
    ) -> PendingRequest {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let req = PendingRequest {
            id,
            msg_type: msg_type.into(),
            plugin: plugin.into(),
            phase: phase.into(),
        };
        self.pending.insert(id, req.clone());
        req
    }

    /// Registers a caller-chosen request ID in the pending table.
    pub fn register(&mut self, req: PendingRequest) {
        if req.id >= self.next_id {
            self.next_id = req.id.saturating_add(1);
        }
        self.pending.insert(req.id, req);
    }

    /// Settles a pending request by `id`, returning `Ok(CorrelatedResponse)` if matched
    /// or `Err(OrphanResponse)` if no request with that `id` was pending.
    ///
    /// The reply type must be one the pending request's type can be answered with
    /// (see [`expected_reply_types`]); a mismatching reply is returned as an orphan
    /// and the request stays pending.
    pub fn settle(
        &mut self,
        id: u64,
        response_type: impl Into<String>,
        result: WireResult,
    ) -> Result<CorrelatedResponse, OrphanResponse> {
        self.settle_for_plugin(id, response_type, None, result)
    }

    /// Like [`Self::settle`], additionally rejecting a reply that claims to come from a
    /// different plugin than the one that owns the pending request. `plugin: None`
    /// means the reply frame did not name a plugin and the check is skipped.
    pub fn settle_for_plugin(
        &mut self,
        id: u64,
        response_type: impl Into<String>,
        plugin: Option<&str>,
        result: WireResult,
    ) -> Result<CorrelatedResponse, OrphanResponse> {
        let response_type = response_type.into();
        let acceptable = match self.pending.get(&id) {
            Some(p) => {
                expected_reply_types(&p.msg_type).contains(&response_type.as_str())
                    && plugin.is_none_or(|claimed| claimed == p.plugin)
            }
            None => false,
        };
        if acceptable && let Some(request) = self.pending.remove(&id) {
            return Ok(CorrelatedResponse {
                request,
                response_type,
                result,
            });
        }
        Err(OrphanResponse {
            id,
            response_type,
            result,
        })
    }

    /// Fails all pending requests belonging to `plugin` (excluding `load`/`unload` if desired
    /// by the caller, or all of them here).
    pub fn fail_plugin(&mut self, plugin: &str, error: WireError) -> Vec<CorrelatedResponse> {
        let ids: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| p.plugin == plugin)
            .map(|(&id, _)| id)
            .collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(request) = self.pending.remove(&id) {
                out.push(CorrelatedResponse {
                    request,
                    response_type: "reply".to_string(),
                    result: WireResult::Err(error.clone()),
                });
            }
        }
        out.sort_by_key(|c| c.request.id);
        out
    }

    /// Fails every pending request (e.g., on host crash/restart).
    pub fn fail_all(&mut self, error: WireError) -> Vec<CorrelatedResponse> {
        let mut out: Vec<CorrelatedResponse> = self
            .pending
            .drain()
            .map(|(_, request)| CorrelatedResponse {
                request,
                response_type: "reply".to_string(),
                result: WireResult::Err(error.clone()),
            })
            .collect();
        out.sort_by_key(|c| c.request.id);
        out
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub fn pending_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.pending.keys().copied().collect();
        ids.sort_unstable();
        ids
    }
}

/// Aggregated output of dispatching a chunk of NDJSON IPC bytes.
#[derive(Debug, Default)]
pub struct BatchDispatchResult {
    /// Concatenated newline-delimited JSON replies ready to write back to the peer.
    pub outbound_ndjson: String,
    pub correlated_responses: Vec<CorrelatedResponse>,
    pub orphan_responses: Vec<OrphanResponse>,
    pub notifications: Vec<RpcNotification>,
    pub oversized_frames: Vec<(Vec<u8>, usize)>,
    pub malformed_frames: Vec<MalformedFrame>,
}

/// Combines streaming [`NdjsonFramer`] and [`RpcBatchCorrelator`] to process
/// arbitrary byte chunks of Bun <-> `zhw` NDJSON traffic in one pass.
#[derive(Debug, Clone)]
pub struct RpcBatchDispatcher {
    pub framer: NdjsonFramer,
    pub correlator: RpcBatchCorrelator,
}

impl Default for RpcBatchDispatcher {
    fn default() -> Self {
        Self::new(max_frame_bytes(DEFAULT_MAX_MEMORY_MB))
    }
}

impl RpcBatchDispatcher {
    pub fn new(max_frame_bytes: usize) -> Self {
        Self {
            framer: NdjsonFramer::new(max_frame_bytes),
            correlator: RpcBatchCorrelator::new(),
        }
    }

    /// Feeds a byte chunk, dispatching inbound requests through `handler`,
    /// correlating inbound replies, and generating oversized-frame refusals.
    pub fn dispatch_chunk<F>(&mut self, chunk: &[u8], mut handler: F) -> BatchDispatchResult
    where
        F: FnMut(&RpcRequest) -> WireResult,
    {
        let frames = self.framer.push(chunk);
        self.process_frames(frames, &mut handler)
    }

    /// Flushes any trailing unterminated frame at EOF through the same pipeline.
    pub fn finish<F>(&mut self, mut handler: F) -> BatchDispatchResult
    where
        F: FnMut(&RpcRequest) -> WireResult,
    {
        let frames = self.framer.finish().into_iter().collect();
        self.process_frames(frames, &mut handler)
    }

    fn process_frames<F>(&mut self, frames: Vec<FramedLine>, handler: &mut F) -> BatchDispatchResult
    where
        F: FnMut(&RpcRequest) -> WireResult,
    {
        let mut out = BatchDispatchResult::default();
        for frame in frames {
            match frame {
                FramedLine::TooLong { head, byte_len } => {
                    let (t, id) = extract_frame_head(&head);
                    if t == "import-reply" {
                        if let Some(id) = id {
                            let err = WireResult::Err(WireError::Internal {
                                message: "the message was larger than the plugin host accepts"
                                    .to_string(),
                            });
                            match self.correlator.settle(id, "import-reply", err) {
                                Ok(c) => out.correlated_responses.push(c),
                                Err(o) => out.orphan_responses.push(o),
                            }
                        }
                    } else if let Some(refusal) = build_refusal_response(&head) {
                        out.outbound_ndjson.push_str(&refusal);
                    }
                    out.oversized_frames.push((head, byte_len));
                }
                FramedLine::Line(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let mut val: Value = match serde_json::from_str(trimmed) {
                        Ok(v) => v,
                        Err(e) => {
                            out.malformed_frames.push(MalformedFrame {
                                raw_line: raw,
                                error: e.to_string(),
                            });
                            continue;
                        }
                    };
                    let msg_type = val
                        .get("t")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let id = val.get("id").and_then(Value::as_u64);

                    match msg_type.as_str() {
                        "reply" | "import-reply" | "call-reply" => {
                            if let Some(id) = id {
                                let claimed_plugin = val
                                    .get("plugin")
                                    .and_then(Value::as_str)
                                    .map(str::to_string);
                                let result: WireResult =
                                    match val.as_object_mut().and_then(|o| o.remove("result")) {
                                        Some(r) => {
                                            serde_json::from_value(r).unwrap_or_else(|e| {
                                                WireResult::Err(WireError::Internal {
                                                    message: format!("malformed WireResult: {e}"),
                                                })
                                            })
                                        }
                                        None => WireResult::Err(WireError::Internal {
                                            message: "missing result in response frame"
                                                .to_string(),
                                        }),
                                    };
                                match self.correlator.settle_for_plugin(
                                    id,
                                    msg_type,
                                    claimed_plugin.as_deref(),
                                    result,
                                ) {
                                    Ok(c) => out.correlated_responses.push(c),
                                    Err(o) => out.orphan_responses.push(o),
                                }
                            } else {
                                out.malformed_frames.push(MalformedFrame {
                                    raw_line: raw,
                                    error: "response frame missing numeric id".to_string(),
                                });
                            }
                        }
                        "call" | "load" | "unload" | "stats" | "import" => {
                            if let Some(id) = id {
                                let req = RpcRequest {
                                    id,
                                    msg_type,
                                    payload: val,
                                };
                                let result = handler(&req);
                                if let Ok(encoded) =
                                    encode_rpc_message(req.reply_type(), Some(req.id), &result)
                                {
                                    out.outbound_ndjson.push_str(&encoded);
                                }
                            } else {
                                // Echo the raw id (if any) in an error reply so the peer does not hang.
                                if let Some(raw_id) = val.get("id") {
                                    let reply_type =
                                        if msg_type == "import" { "import-reply" } else { "reply" };
                                    let err = WireResult::Err(WireError::Internal {
                                        message: "request id must be a non-negative integer"
                                            .to_string(),
                                    });
                                    let reply = json!({ "t": reply_type, "id": raw_id, "result": err });
                                    if let Ok(mut line) = serde_json::to_string(&reply) {
                                        line.push('\n');
                                        out.outbound_ndjson.push_str(&line);
                                    }
                                }
                                out.malformed_frames.push(MalformedFrame {
                                    raw_line: raw,
                                    error: "request frame missing numeric id".to_string(),
                                });
                            }
                        }
                        _ => {
                            out.notifications.push(RpcNotification {
                                msg_type,
                                payload: val,
                            });
                        }
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_copy_parse_ndjson_frames_handles_crlf_and_remainder() {
        let input = b"{\"t\":\"heartbeat\",\"ts\":1}\r\n{\"t\":\"heartbeat\",\"ts\":2}\n{\"t\":\"partial\"";
        let parsed = parse_ndjson_frames(input);
        assert_eq!(
            parsed.frames,
            vec![
                BorrowedFrame::Line(br#"{"t":"heartbeat","ts":1}"#),
                BorrowedFrame::Line(br#"{"t":"heartbeat","ts":2}"#),
            ]
        );
        assert_eq!(parsed.remainder, br#"{"t":"partial""#);
    }

    #[test]
    fn ndjson_framer_reassembles_split_utf8_and_crlf_across_chunks() {
        let mut framer = NdjsonFramer::new(1024);
        // Multi-byte UTF-8: "café — 🚀"
        let full = "{\"t\":\"log\",\"message\":\"café — 🚀\"}\r\n{\"t\":\"heartbeat\",\"ts\":9}\n";
        let bytes = full.as_bytes();

        // Feed 1 byte at a time so every multi-byte UTF-8 sequence and `\r\n` is split across chunks.
        let mut collected = Vec::new();
        for b in bytes {
            collected.extend(framer.push(std::slice::from_ref(b)));
        }
        assert_eq!(framer.finish(), None);
        assert_eq!(
            collected,
            vec![
                FramedLine::Line("{\"t\":\"log\",\"message\":\"café — 🚀\"}".to_string()),
                FramedLine::Line("{\"t\":\"heartbeat\",\"ts\":9}".to_string()),
            ]
        );
    }

    #[test]
    fn oversized_frame_is_dropped_without_losing_subsequent_frames() {
        let mut framer = NdjsonFramer::new(64);
        let mut payload = br#"{"t":"call","id":42,"plugin":"p","args":[""#.to_vec();
        payload.extend(std::iter::repeat_n(b'x', 2000));
        payload.extend_from_slice(b"\"]}\r\n{\"t\":\"stats\",\"id\":43}\n");

        // Feed in small 17-byte slices to test streaming oversized state transitions.
        let mut frames = Vec::new();
        for chunk in payload.chunks(17) {
            frames.extend(framer.push(chunk));
        }
        assert_eq!(frames.len(), 2);
        match &frames[0] {
            FramedLine::TooLong { head, byte_len } => {
                assert!(*byte_len > 2000);
                assert!(head.len() <= FRAME_HEAD_BYTES);
                assert_eq!(extract_frame_head(head), ("call".to_string(), Some(42)));
                let refusal = build_refusal_response(head).unwrap();
                let v: Value = serde_json::from_str(refusal.trim()).unwrap();
                assert_eq!(v["t"], "reply");
                assert_eq!(v["id"], 42);
                assert_eq!(v["result"]["ok"], false);
                assert_eq!(v["result"]["error"]["kind"], "internal");
            }
            other => panic!("expected TooLong, got {other:?}"),
        }
        assert_eq!(frames[1], FramedLine::Line(r#"{"t":"stats","id":43}"#.to_string()));
    }

    #[test]
    fn exact_limit_line_with_lf_or_crlf_is_accepted() {
        let mut f1 = NdjsonFramer::new(10);
        assert_eq!(
            f1.push(b"0123456789\n"),
            vec![FramedLine::Line("0123456789".to_string())]
        );

        let mut f2 = NdjsonFramer::new(10);
        // Split right between `\r` and `\n` at the exact limit.
        assert!(f2.push(b"0123456789\r").is_empty());
        assert_eq!(
            f2.push(b"\n"),
            vec![FramedLine::Line("0123456789".to_string())]
        );

        let mut f3 = NdjsonFramer::new(10);
        assert!(matches!(
            f3.push(b"01234567890\n").as_slice(),
            [FramedLine::TooLong { byte_len: 11, .. }]
        ));
    }

    #[test]
    fn max_frame_bytes_matches_zhw_budget_invariants() {
        let default = max_frame_bytes(DEFAULT_MAX_MEMORY_MB);
        assert!(default > (256 << 20) / 3 * 4 + (1000 * 64 << 10));
        assert!(max_frame_bytes(512) > default);
        assert!(max_frame_bytes(usize::MAX) > default);
    }

    #[test]
    fn encode_rpc_response_and_batch_dispatch_correlate_requests_and_replies() {
        let mut dispatcher = RpcBatchDispatcher::new(4096);
        let req1 = dispatcher.correlator.allocate("call", "p@x.org", "lifecycle#startup");
        let req2 = dispatcher.correlator.allocate("stats", "p@x.org", "stats");
        assert_eq!(req1.id, 1);
        assert_eq!(req2.id, 2);
        assert_eq!(dispatcher.correlator.pending_count(), 2);

        let reply1 = encode_rpc_ok(req1.id, json!({"started": true})).unwrap();
        let reply2 = encode_rpc_error(
            req2.id,
            WireError::Timeout {
                ms: 5000,
                phase: "stats".to_string(),
            },
        )
        .unwrap();
        let batch = format!(
            "{reply1}{{\"t\":\"call\",\"id\":99,\"plugin\":\"p@x.org\",\"iface\":\"demo\",\"fn\":\"ping\",\"args\":[\"hi\"]}}\r\n{{\"t\":\"heartbeat\",\"ts\":1234}}\n{reply2}"
        );

        let res = dispatcher.dispatch_chunk(batch.as_bytes(), |req| {
            assert_eq!(req.id, 99);
            assert_eq!(req.msg_type, "call");
            WireResult::Ok(json!({"pong": req.payload["args"][0]}))
        });

        assert_eq!(dispatcher.correlator.pending_count(), 0);
        assert_eq!(res.correlated_responses.len(), 2);
        assert_eq!(res.correlated_responses[0].request.id, 1);
        assert_eq!(
            res.correlated_responses[0].result,
            WireResult::Ok(json!({"started": true}))
        );
        assert_eq!(res.correlated_responses[1].request.id, 2);
        assert_eq!(
            res.correlated_responses[1].result,
            WireResult::Err(WireError::Timeout {
                ms: 5000,
                phase: "stats".to_string(),
            })
        );
        assert_eq!(res.notifications.len(), 1);
        assert_eq!(res.notifications[0].msg_type, "heartbeat");
        assert!(res.malformed_frames.is_empty());

        let outbound: Value = serde_json::from_str(res.outbound_ndjson.trim()).unwrap();
        assert_eq!(outbound["t"], "reply");
        assert_eq!(outbound["id"], 99);
        assert_eq!(outbound["result"]["ok"], true);
        assert_eq!(outbound["result"]["value"]["pong"], "hi");
    }

    #[test]
    fn oversized_import_reply_still_settles_pending_correlator() {
        let mut dispatcher = RpcBatchDispatcher::new(64);
        let pending = dispatcher
            .correlator
            .allocate("import", "p@x.org", "library#get");
        let mut huge = format!(r#"{{"t":"import-reply","id":{},"result":{{"ok":true,"value":""#, pending.id)
            .into_bytes();
        huge.extend(std::iter::repeat_n(b'a', 500));
        huge.extend_from_slice(b"\"}}}\n");

        let res = dispatcher.dispatch_chunk(&huge, |_| WireResult::Ok(Value::Null));
        assert_eq!(dispatcher.correlator.pending_count(), 0);
        assert_eq!(res.oversized_frames.len(), 1);
        assert_eq!(res.correlated_responses.len(), 1);
        assert_eq!(res.correlated_responses[0].request.id, pending.id);
        assert!(matches!(
            res.correlated_responses[0].result,
            WireResult::Err(WireError::Internal { .. })
        ));
    }

    #[test]
    fn extract_frame_head_ignores_nested_and_string_lookalikes() {
        let head = br#"{"args":"\"id\":7","nested":{"id":5,"t":"x"},"t":"call","id":9,"more":[1"#;
        assert_eq!(extract_frame_head(head), ("call".to_string(), Some(9)));
        assert_eq!(extract_frame_head(b"not json"), (String::new(), None));
        // id cut off mid-number is not trusted
        assert_eq!(extract_frame_head(br#"{"t":"call","id":12"#), ("call".to_string(), None));
    }

    #[test]
    fn request_with_non_integer_id_gets_error_reply() {
        let mut d = RpcBatchDispatcher::new(4096);
        let res = d.dispatch_chunk(b"{\"t\":\"call\",\"id\":\"abc\"}\n", |_| WireResult::Ok(Value::Null));
        let v: Value = serde_json::from_str(res.outbound_ndjson.trim()).unwrap();
        assert_eq!(v["t"], "reply");
        assert_eq!(v["id"], "abc");
        assert_eq!(v["result"]["ok"], false);
        assert_eq!(res.malformed_frames.len(), 1);
    }

    #[test]
    fn mismatched_reply_type_or_plugin_does_not_settle() {
        let mut c = RpcBatchCorrelator::new();
        let req = c.allocate("import", "p@x.org", "library#get");
        let ok = WireResult::Ok(Value::Null);
        assert!(c.settle(req.id, "reply", ok.clone()).is_err());
        assert!(c.settle_for_plugin(req.id, "import-reply", Some("evil@x.org"), ok.clone()).is_err());
        assert_eq!(c.pending_count(), 1);
        assert!(c.settle_for_plugin(req.id, "import-reply", Some("p@x.org"), ok).is_ok());
    }
}
