//! Chrome native-messaging framing (`connector-host/src/frames.ts` + `stdout.ts`).
//!
//! Each message is a 4-byte little-endian unsigned length prefix followed by that many bytes of
//! UTF-8 JSON. Chrome limits inbound messages (extension -> host) to 64 MiB and outbound messages
//! (host -> extension) to 1 MB (`1_000_000` bytes). Responses larger than `RESPONSE_CHUNK_BYTES`
//! are split into a `res` header frame followed by base64-encoded `rc` chunk frames.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::io::{Read, Write};
use std::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Serialize;
use serde_json::Value;

/// Largest frame accepted from the extension (Chrome's own limit is 64 MiB).
pub const MAX_IN_FRAME: usize = 64 * 1024 * 1024;
/// Largest frame sent to the extension (Chrome's limit is 1 MB; stay under it).
pub const MAX_OUT_FRAME: usize = 1_000_000;
/// Raw bytes per response chunk: base64 makes it 4/3 larger, plus a small JSON envelope.
pub const RESPONSE_CHUNK_BYTES: usize = 600_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    FrameTooLarge {
        len: usize,
        limit: usize,
        outbound: bool,
    },
    Json(String),
    Io(String),
    UnexpectedEof,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge {
                len,
                outbound: true,
                ..
            } => write!(
                f,
                "frame of {len} bytes exceeds the 1 MB native-messaging limit"
            ),
            Self::FrameTooLarge {
                len,
                outbound: false,
                ..
            } => write!(f, "incoming frame of {len} bytes exceeds the 64 MB limit"),
            Self::Json(msg) => write!(f, "invalid frame JSON: {msg}"),
            Self::Io(msg) => write!(f, "frame I/O error: {msg}"),
            Self::UnexpectedEof => write!(f, "unexpected EOF while reading native-messaging frame"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<serde_json::Error> for FrameError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err.to_string())
    }
}

impl From<std::io::Error> for FrameError {
    fn from(err: std::io::Error) -> Self {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            Self::UnexpectedEof
        } else {
            Self::Io(err.to_string())
        }
    }
}

/// Encode pre-serialized UTF-8 JSON bytes as a 4-byte LE length-prefixed native-messaging frame.
pub fn encode_frame_bytes(body: &[u8]) -> Result<Vec<u8>, FrameError> {
    if body.len() > MAX_OUT_FRAME {
        return Err(FrameError::FrameTooLarge {
            len: body.len(),
            limit: MAX_OUT_FRAME,
            outbound: true,
        });
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

/// Serialize `msg` to UTF-8 JSON and wrap it in a 4-byte LE length-prefixed frame.
pub fn encode_frame<T: Serialize + ?Sized>(msg: &T) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(msg)?;
    encode_frame_bytes(&body)
}

/// Incremental decoder: feed it stdin chunks, get back complete decoded JSON messages.
#[derive(Debug, Default)]
pub struct FrameReader {
    parts: VecDeque<Vec<u8>>,
    front_offset: usize,
    have: usize,
    /// Largest frame length seen (tests check it against the 1 MB / 64 MB limits).
    max_len: usize,
}

impl FrameReader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn max_len(&self) -> usize {
        self.max_len
    }

    /// True if unread bytes remain buffered (e.g. a partial frame at EOF).
    pub fn has_pending(&self) -> bool {
        self.have > 0
    }

    fn peek_len(&self) -> u32 {
        let mut hdr = [0u8; 4];
        let mut copied = 0;
        for (idx, part) in self.parts.iter().enumerate() {
            let start = if idx == 0 { self.front_offset } else { 0 };
            let avail = &part[start..];
            let take = (4 - copied).min(avail.len());
            hdr[copied..copied + take].copy_from_slice(&avail[..take]);
            copied += take;
            if copied == 4 {
                break;
            }
        }
        u32::from_le_bytes(hdr)
    }

    fn take(&mut self, n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(n);
        let mut remaining = n;
        while remaining > 0 {
            let Some(front) = self.parts.front() else {
                break;
            };
            let avail = front.len() - self.front_offset;
            let k = avail.min(remaining);
            out.extend_from_slice(&front[self.front_offset..self.front_offset + k]);
            self.front_offset += k;
            remaining -= k;
            if self.front_offset >= front.len() {
                self.parts.pop_front();
                self.front_offset = 0;
            }
        }
        self.have -= n - remaining;
        out
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<Value>, FrameError> {
        if !chunk.is_empty() {
            self.parts.push_back(chunk.to_vec());
            self.have += chunk.len();
        }
        let mut out = Vec::new();
        while self.have >= 4 {
            let len = self.peek_len() as usize;
            self.max_len = self.max_len.max(len);
            if len > MAX_IN_FRAME {
                return Err(FrameError::FrameTooLarge {
                    len,
                    limit: MAX_IN_FRAME,
                    outbound: false,
                });
            }
            if self.have < 4 + len {
                break;
            }
            let _ = self.take(4);
            let payload = self.take(len);
            let val: Value = serde_json::from_slice(&payload)?;
            out.push(val);
        }
        Ok(out)
    }
}

/// Read one complete native-messaging frame synchronously from `reader`.
///
/// Returns `Ok(None)` on a clean EOF right at a frame boundary (0 bytes read for the header).
/// Returns `Err(FrameError::UnexpectedEof)` if EOF occurs mid-header or mid-payload.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Value>, FrameError> {
    let mut hdr = [0u8; 4];
    let mut read_hdr = 0;
    while read_hdr < 4 {
        match reader.read(&mut hdr[read_hdr..]) {
            Ok(0) => {
                return if read_hdr == 0 {
                    Ok(None)
                } else {
                    Err(FrameError::UnexpectedEof)
                };
            }
            Ok(n) => read_hdr += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(FrameError::from(e)),
        }
    }

    let len = u32::from_le_bytes(hdr) as usize;
    if len > MAX_IN_FRAME {
        return Err(FrameError::FrameTooLarge {
            len,
            limit: MAX_IN_FRAME,
            outbound: false,
        });
    }

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    let val: Value = serde_json::from_slice(&payload)?;
    Ok(Some(val))
}

#[derive(Serialize)]
struct ResponseHeader<'a> {
    t: &'static str,
    id: &'a Value,
    status: u16,
    headers: &'a BTreeMap<String, String>,
    n: usize,
}

#[derive(Serialize)]
struct ResponseChunk<'a> {
    t: &'static str,
    id: &'a Value,
    seq: usize,
    data: String,
}

/// Encode a response as native-messaging frames: one `res` header, then the body as
/// base64 `rc` chunks (each under the 1 MB limit).
pub fn response_frames(
    id: &Value,
    status: u16,
    headers: &BTreeMap<String, String>,
    body: &[u8],
) -> Result<Vec<u8>, FrameError> {
    let n = body.len().div_ceil(RESPONSE_CHUNK_BYTES);
    let hdr_frame = encode_frame(&ResponseHeader {
        t: "res",
        id,
        status,
        headers,
        n,
    })?;
    let mut out = Vec::with_capacity(hdr_frame.len() + n * 1024);
    out.extend_from_slice(&hdr_frame);
    for (seq, chunk) in body.chunks(RESPONSE_CHUNK_BYTES).enumerate() {
        let frame = encode_frame(&ResponseChunk {
            t: "rc",
            id,
            seq,
            data: BASE64.encode(chunk),
        })?;
        out.extend_from_slice(&frame);
    }
    Ok(out)
}

/// Write a single frame directly to `writer` and flush.
pub fn write_frame<W: Write, T: Serialize + ?Sized>(
    writer: &mut W,
    msg: &T,
) -> Result<(), FrameError> {
    let bytes = encode_frame(msg)?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

#[derive(Debug)]
struct WriterState<W: Write> {
    writer: W,
    closed: bool,
}

/// Thread-safe native-messaging output channel (`stdout.ts` parity).
///
/// Serializes frame writes across worker threads. Once the underlying pipe returns an error
/// (e.g. broken pipe when the browser closes the host) or is explicitly closed, subsequent
/// writes are dropped cleanly without panicking or propagating pipe errors.
#[derive(Debug)]
pub struct FrameWriter<W: Write> {
    inner: Mutex<WriterState<W>>,
}

impl<W: Write> FrameWriter<W> {
    pub fn new(writer: W) -> Self {
        Self {
            inner: Mutex::new(WriterState {
                writer,
                closed: false,
            }),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }

    pub fn close(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed = true;
    }

    /// Write raw pre-framed bytes to the stream. Returns `false` if the stream is closed or failed.
    pub fn write_bytes(&self, bytes: &[u8]) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return false;
        }
        if guard.writer.write_all(bytes).is_err() || guard.writer.flush().is_err() {
            guard.closed = true;
            return false;
        }
        true
    }

    /// Encode and write one message frame.
    ///
    /// Returns `Err` if encoding itself fails (e.g. frame exceeds 1 MB), or `Ok(written)` where
    /// `false` indicates the output pipe was closed or errored and later writes are dropped.
    pub fn write_frame<T: Serialize + ?Sized>(&self, msg: &T) -> Result<bool, FrameError> {
        let bytes = encode_frame(msg)?;
        Ok(self.write_bytes(&bytes))
    }

    pub fn into_inner(self) -> W {
        self.inner
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .writer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{self, Cursor};
    use zn_core::files::replace::decode_base64;

    #[test]
    fn encode_and_decode_round_trip_with_chunked_reads() {
        let m1 = json!({"t": "ping", "id": 1, "utf8": "héllo 日本語"});
        let m2 = json!({"t": "req", "id": "abc", "n": 42});
        let mut stream = encode_frame(&m1).unwrap();
        stream.extend_from_slice(&encode_frame(&m2).unwrap());

        let mut reader = FrameReader::new();
        let mut decoded = Vec::new();
        // Feed 1 byte at a time so even the 4-byte length prefix is split across reads.
        for b in stream.chunks(1) {
            decoded.extend(reader.push(b).unwrap());
        }
        assert_eq!(decoded, vec![m1, m2]);
        assert!(!reader.has_pending());
        assert!(reader.max_len() > 0);
    }

    #[test]
    fn encode_rejects_frames_over_1mb() {
        let big = json!({ "s": "x".repeat(MAX_OUT_FRAME + 1) });
        let err = encode_frame(&big).unwrap_err();
        assert!(matches!(
            err,
            FrameError::FrameTooLarge {
                outbound: true,
                limit: MAX_OUT_FRAME,
                ..
            }
        ));
        assert!(err.to_string().contains("1 MB native-messaging limit"));
    }

    #[test]
    fn reader_rejects_frames_over_64mb() {
        let len = (MAX_IN_FRAME + 1) as u32;
        let mut reader = FrameReader::new();
        let err = reader.push(&len.to_le_bytes()).unwrap_err();
        assert!(matches!(
            err,
            FrameError::FrameTooLarge {
                outbound: false,
                limit: MAX_IN_FRAME,
                ..
            }
        ));
        assert_eq!(reader.max_len(), MAX_IN_FRAME + 1);
    }

    #[test]
    fn read_frame_handles_clean_eof_and_truncated_eof() {
        let m = json!({"hello": "world"});
        let frame = encode_frame(&m).unwrap();

        let mut cur = Cursor::new(frame.clone());
        assert_eq!(read_frame(&mut cur).unwrap(), Some(m));
        assert_eq!(read_frame(&mut cur).unwrap(), None);

        // Truncated header
        let mut trunc_hdr = Cursor::new(&frame[..2]);
        assert_eq!(
            read_frame(&mut trunc_hdr).unwrap_err(),
            FrameError::UnexpectedEof
        );

        // Truncated body
        let mut trunc_body = Cursor::new(&frame[..frame.len() - 1]);
        assert_eq!(
            read_frame(&mut trunc_body).unwrap_err(),
            FrameError::UnexpectedEof
        );
    }

    #[test]
    fn response_frames_splits_large_body_and_handles_empty_body() {
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".into(), "application/octet-stream".into());

        // Empty body -> 1 header frame with n=0, 0 rc frames
        let empty_raw = response_frames(&json!(7), 204, &headers, &[]).unwrap();
        let mut reader = FrameReader::new();
        let empty_frames = reader.push(&empty_raw).unwrap();
        assert_eq!(empty_frames.len(), 1);
        assert_eq!(empty_frames[0]["t"], "res");
        assert_eq!(empty_frames[0]["id"], 7);
        assert_eq!(empty_frames[0]["status"], 204);
        assert_eq!(empty_frames[0]["n"], 0);

        // Multi-chunk body -> 1.4 MiB -> n=3 chunks
        let body: Vec<u8> = (0..(RESPONSE_CHUNK_BYTES * 2 + 123))
            .map(|i| (i % 251) as u8)
            .collect();
        let raw = response_frames(&json!("req-9"), 200, &headers, &body).unwrap();
        let mut reader2 = FrameReader::new();
        let frames = reader2.push(&raw).unwrap();
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[0]["t"], "res");
        assert_eq!(frames[0]["n"], 3);
        assert!(reader2.max_len() <= MAX_OUT_FRAME);

        let mut reassembled = Vec::new();
        for (idx, f) in frames[1..].iter().enumerate() {
            assert_eq!(f["t"], "rc");
            assert_eq!(f["id"], "req-9");
            assert_eq!(f["seq"], idx);
            reassembled.extend(decode_base64(f["data"].as_str().unwrap()).unwrap());
        }
        assert_eq!(reassembled, body);
    }

    #[test]
    fn frame_writer_drops_after_error_or_close() {
        struct FailingWriter {
            writes: usize,
            fail_next: bool,
        }
        impl Write for FailingWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.fail_next {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "EPIPE"));
                }
                self.writes += 1;
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let fw = FrameWriter::new(FailingWriter {
            writes: 0,
            fail_next: false,
        });
        assert!(fw.write_frame(&json!({"ok": 1})).unwrap());
        assert!(!fw.is_closed());
        fw.close();
        assert!(!fw.write_frame(&json!({"ok": 2})).unwrap());
        assert_eq!(fw.into_inner().writes, 1);

        let fw_err = FrameWriter::new(FailingWriter {
            writes: 0,
            fail_next: true,
        });
        assert!(!fw_err.write_bytes(b"abc"));
        assert!(fw_err.is_closed());
        // Subsequent writes do not panic or hit inner writer
        assert!(!fw_err.write_bytes(b"def"));
        assert_eq!(fw_err.into_inner().writes, 0);
    }

    /// Wire base64 vectors recorded with `base64 0.22.1` must encode and decode identically.
    #[test]
    fn base64_0_22_wire_fixture_matches() {
        let cases: &[(&[u8], &str)] = &[
            (b"", ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (
                b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR",
                "iVBORw0KGgoAAAANSUhEUg==",
            ),
        ];
        for &(raw, expected) in cases {
            assert_eq!(BASE64.encode(raw), expected);
            assert_eq!(decode_base64(expected).unwrap(), raw);
        }
    }
}
