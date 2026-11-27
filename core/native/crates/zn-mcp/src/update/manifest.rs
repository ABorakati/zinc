//! Update manifest validation, canonical JSON, pure-Rust Ed25519 signature verification,
//! updater state machine, and update orchestration
//! (`core/src/update/manifest.ts`, `core/src/update/machine.ts`, `core/src/update/updater.ts`).
//!
//! Pure Rust and `wasm32-unknown-unknown` compatible.

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_base::error::CoreError;
use zn_base::traits::Clock;
use crate::update::platform::{SelfReplace, UpdatePlatform, feed_url_for, manifest_platform};
use zn_base::util::version::{compare_versions, is_newer, parse_version};

// ---------------------------------------------------------------- errors & manifest types

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateErrorCode {
    Malformed,
    BadSignature,
    NoKey,
    InsecureUrl,
    TooLarge,
    HashMismatch,
    SizeMismatch,
    Network,
    Http,
    Installer,
    Disabled,
    NoFeed,
    Busy,
    WrongPlatform,
}

impl UpdateErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::BadSignature => "bad-signature",
            Self::NoKey => "no-key",
            Self::InsecureUrl => "insecure-url",
            Self::TooLarge => "too-large",
            Self::HashMismatch => "hash-mismatch",
            Self::SizeMismatch => "size-mismatch",
            Self::Network => "network",
            Self::Http => "http",
            Self::Installer => "installer",
            Self::Disabled => "disabled",
            Self::NoFeed => "no-feed",
            Self::Busy => "busy",
            Self::WrongPlatform => "wrong-platform",
        }
    }
}

impl fmt::Display for UpdateErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateError {
    pub code: UpdateErrorCode,
    pub message: String,
}

impl UpdateError {
    pub fn new(code: UpdateErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UpdateError {}

impl From<UpdateError> for CoreError {
    fn from(e: UpdateError) -> Self {
        CoreError::InvalidInput(format!("{}: {}", e.code, e.message))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsignedManifest {
    pub version: String,
    pub released_at: String,
    pub notes: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub version: String,
    pub released_at: String,
    pub notes: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivateJwk {
    pub kty: String,
    pub crv: String,
    pub d: String,
    pub x: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPair {
    /// Raw 32-byte public key, base64.
    pub public_key: String,
    /// Raw 32-byte Ed25519 seed.
    pub seed: [u8; 32],
    /// Private key as JWK.
    pub private_jwk: PrivateJwk,
}

// ---------------------------------------------------------------- canonical JSON

fn canon_value(v: &Value, out: &mut String) {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            out.push_str(&serde_json::to_string(v).unwrap_or_else(|_| "null".to_owned()));
        }
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canon_value(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_unstable();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_owned()));
                out.push(':');
                canon_value(&map[*k], out);
            }
            out.push('}');
        }
    }
}

/// Canonical UTF-8 bytes signed by Ed25519: manifest minus `"signature"`, keys sorted recursively, no whitespace.
pub fn canonical_bytes(m: &Value) -> Vec<u8> {
    let Some(obj) = m.as_object() else {
        let mut s = String::new();
        canon_value(m, &mut s);
        return s.into_bytes();
    };
    let mut rest = Map::new();
    for (k, v) in obj {
        if k != "signature" {
            rest.insert(k.clone(), v.clone());
        }
    }
    let mut s = String::new();
    canon_value(&Value::Object(rest), &mut s);
    s.into_bytes()
}

// ---------------------------------------------------------------- base64 / base64url

const B64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode_base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn encode_base64url(bytes: &[u8]) -> String {
    encode_base64(bytes)
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_owned()
}

fn b64_val(b: u8) -> Option<u32> {
    match b {
        b'A'..=b'Z' => Some((b - b'A') as u32),
        b'a'..=b'z' => Some((b - b'a' + 26) as u32),
        b'0'..=b'9' => Some((b - b'0' + 52) as u32),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Decode standard or URL-safe base64 (ignores ASCII whitespace, optional `=` padding).
pub fn decode_base64_flex(input: &str) -> Result<Vec<u8>, ()> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    let unpadded = clean.strip_suffix(b"==").or_else(|| clean.strip_suffix(b"=")).unwrap_or(&clean);
    let mut out = Vec::with_capacity(unpadded.len() * 3 / 4);
    let mut i = 0;
    while i < unpadded.len() {
        let rem = unpadded.len() - i;
        if rem == 1 {
            return Err(());
        }
        let a = b64_val(unpadded[i]).ok_or(())?;
        let b = b64_val(unpadded[i + 1]).ok_or(())?;
        let c = if rem >= 3 {
            b64_val(unpadded[i + 2]).ok_or(())?
        } else {
            0
        };
        let d = if rem >= 4 {
            b64_val(unpadded[i + 3]).ok_or(())?
        } else {
            0
        };
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push((n >> 16) as u8);
        if rem >= 3 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if rem >= 4 {
            out.push((n & 0xff) as u8);
        }
        i += 4;
    }
    Ok(out)
}

/// The base64 public key that belongs to a private JWK.
pub fn public_key_of_jwk(x_b64url: &str) -> Result<String, UpdateError> {
    let raw = decode_base64_flex(x_b64url)
        .map_err(|()| UpdateError::new(UpdateErrorCode::NoKey, "invalid JWK public key"))?;
    Ok(encode_base64(&raw))
}

// ---------------------------------------------------------------- pure-Rust SHA-512 (FIPS 180-4)

struct Sha512 {
    state: [u64; 8],
    len_lo: u64,
    len_hi: u64,
    buf: [u8; 128],
    buf_len: usize,
}

impl Sha512 {
    const K: [u64; 80] = [
        0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
        0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
        0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
        0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
        0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
        0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
        0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
        0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
        0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
        0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
        0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
        0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
        0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
        0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
        0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
        0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
        0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
        0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
        0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
        0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667f3bcc908,
                0xbb67ae8584caa73b,
                0x3c6ef372fe94f82b,
                0xa54ff53a5f1d36f1,
                0x510e527fade682d1,
                0x9b05688c2b3e6c1f,
                0x1f83d9abfb41bd6b,
                0x5be0cd19137e2179,
            ],
            len_lo: 0,
            len_hi: 0,
            buf: [0; 128],
            buf_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        let bits = (data.len() as u64).wrapping_mul(8);
        let (new_lo, carry) = self.len_lo.overflowing_add(bits);
        self.len_lo = new_lo;
        self.len_hi = self
            .len_hi
            .wrapping_add((data.len() as u64) >> 61)
            .wrapping_add(u64::from(carry));

        if self.buf_len > 0 {
            let take = (128 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 128 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 128 {
            let block: &[u8; 128] = data[..128].try_into().unwrap();
            self.compress(block);
            data = &data[128..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 128]) {
        let mut w = [0u64; 80];
        for i in 0..16 {
            w[i] = u64::from_be_bytes(block[i * 8..i * 8 + 8].try_into().unwrap());
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn finalize(mut self) -> [u8; 64] {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 112 {
            self.buf[self.buf_len..128].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..112].fill(0);
        self.buf[112..120].copy_from_slice(&self.len_hi.to_be_bytes());
        self.buf[120..128].copy_from_slice(&self.len_lo.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        let mut out = [0u8; 64];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

fn sha512_parts(parts: &[&[u8]]) -> [u8; 64] {
    let mut h = Sha512::new();
    for p in parts {
        h.update(p);
    }
    h.finalize()
}

// ---------------------------------------------------------------- pure-Rust Ed25519 (RFC 8032)

/// Field element mod `p = 2^255 - 19` in radix `2^51`.
#[derive(Clone, Copy, Debug)]
struct Fe([u64; 5]);

const MASK51: u64 = (1u64 << 51) - 1;

impl Fe {
    const ZERO: Fe = Fe([0, 0, 0, 0, 0]);
    const ONE: Fe = Fe([1, 0, 0, 0, 0]);
    fn d() -> Fe {
        Fe::from_bytes_255(&[
            0xa3, 0x78, 0x59, 0x13, 0xca, 0x4d, 0xeb, 0x75, 0xab, 0xd8, 0x41, 0x41, 0x4d, 0x0a,
            0x70, 0x00, 0x98, 0xe8, 0x79, 0x77, 0x79, 0x40, 0xc7, 0x8c, 0x73, 0xfe, 0x6f, 0x2b,
            0xee, 0x6c, 0x03, 0x52,
        ])
    }

    fn d2() -> Fe {
        let d = Fe::d();
        d.add(d)
    }

    fn sqrtm1() -> Fe {
        Fe::from_bytes_255(&[
            0xb0, 0xa0, 0x0e, 0x4a, 0x27, 0x1b, 0xee, 0xc4, 0x78, 0xe4, 0x2f, 0xad, 0x06, 0x18,
            0x43, 0x2f, 0xa7, 0xd7, 0xfb, 0x3d, 0x99, 0x00, 0x4d, 0x2b, 0x0b, 0xdf, 0xc1, 0x4f,
            0x80, 0x24, 0x83, 0x2b,
        ])
    }

    #[inline]
    fn reduce_weak(mut h: [u64; 5]) -> Fe {
        let mut c = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c;
        c = h[1] >> 51;
        h[1] &= MASK51;
        h[2] += c;
        c = h[2] >> 51;
        h[2] &= MASK51;
        h[3] += c;
        c = h[3] >> 51;
        h[3] &= MASK51;
        h[4] += c;
        c = h[4] >> 51;
        h[4] &= MASK51;
        h[0] += c * 19;
        Fe(h)
    }

    #[inline]
    fn add(self, o: Fe) -> Fe {
        Self::reduce_weak([
            self.0[0] + o.0[0],
            self.0[1] + o.0[1],
            self.0[2] + o.0[2],
            self.0[3] + o.0[3],
            self.0[4] + o.0[4],
        ])
    }

    #[inline]
    fn sub(self, o: Fe) -> Fe {
        // Add 2*p before subtracting so each limb stays non-negative (canonical o limbs < 2^51).
        let a = self.canonical();
        let b = o.canonical();
        Self::reduce_weak([
            a.0[0] + ((1u64 << 52) - 38) - b.0[0],
            a.0[1] + ((1u64 << 52) - 2) - b.0[1],
            a.0[2] + ((1u64 << 52) - 2) - b.0[2],
            a.0[3] + ((1u64 << 52) - 2) - b.0[3],
            a.0[4] + ((1u64 << 52) - 2) - b.0[4],
        ])
    }

    #[inline]
    fn neg(self) -> Fe {
        Fe::ZERO.sub(self)
    }

    #[inline]
    fn mul(self, o: Fe) -> Fe {
        let a = self.0;
        let b = o.0;
        let a0 = a[0] as u128;
        let a1 = a[1] as u128;
        let a2 = a[2] as u128;
        let a3 = a[3] as u128;
        let a4 = a[4] as u128;
        let b0 = b[0] as u128;
        let b1 = b[1] as u128;
        let b2 = b[2] as u128;
        let b3 = b[3] as u128;
        let b4 = b[4] as u128;
        let b1_19 = b1 * 19;
        let b2_19 = b2 * 19;
        let b3_19 = b3 * 19;
        let b4_19 = b4 * 19;

        let mut t0 = a0 * b0 + a1 * b4_19 + a2 * b3_19 + a3 * b2_19 + a4 * b1_19;
        let mut t1 = a0 * b1 + a1 * b0 + a2 * b4_19 + a3 * b3_19 + a4 * b2_19;
        let mut t2 = a0 * b2 + a1 * b1 + a2 * b0 + a3 * b4_19 + a4 * b3_19;
        let mut t3 = a0 * b3 + a1 * b2 + a2 * b1 + a3 * b0 + a4 * b4_19;
        let mut t4 = a0 * b4 + a1 * b3 + a2 * b2 + a3 * b1 + a4 * b0;

        t1 += t0 >> 51;
        let r0 = (t0 as u64) & MASK51;
        t2 += t1 >> 51;
        let r1 = (t1 as u64) & MASK51;
        t3 += t2 >> 51;
        let r2 = (t2 as u64) & MASK51;
        t4 += t3 >> 51;
        let r3 = (t3 as u64) & MASK51;
        let carry = t4 >> 51;
        let r4 = (t4 as u64) & MASK51;

        t0 = (r0 as u128) + carry * 19;
        let r0 = (t0 as u64) & MASK51;
        let r1 = r1 + ((t0 >> 51) as u64);
        Self::reduce_weak([r0, r1, r2, r3, r4])
    }

    #[inline]
    fn sq(self) -> Fe {
        self.mul(self)
    }

    fn canonical(self) -> Fe {
        let mut h = Self::reduce_weak(self.0).0;
        let mut c = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c;
        c = h[1] >> 51;
        h[1] &= MASK51;
        h[2] += c;
        c = h[2] >> 51;
        h[2] &= MASK51;
        h[3] += c;
        c = h[3] >> 51;
        h[3] &= MASK51;
        h[4] += c;
        c = h[4] >> 51;
        h[4] &= MASK51;
        h[0] += c * 19;
        c = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c;

        // Check if >= p = 2^255 - 19
        let mut q = (h[0] + 19) >> 51;
        q = (h[1] + q) >> 51;
        q = (h[2] + q) >> 51;
        q = (h[3] + q) >> 51;
        q = (h[4] + q) >> 51;
        h[0] += 19 * q;
        c = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c;
        c = h[1] >> 51;
        h[1] &= MASK51;
        h[2] += c;
        c = h[2] >> 51;
        h[2] &= MASK51;
        h[3] += c;
        c = h[3] >> 51;
        h[3] &= MASK51;
        h[4] += c;
        h[4] &= MASK51;
        Fe(h)
    }

    fn eq(self, o: Fe) -> bool {
        self.canonical().0 == o.canonical().0
    }

    fn is_zero(self) -> bool {
        self.canonical().0 == [0, 0, 0, 0, 0]
    }

    fn to_bytes(self) -> [u8; 32] {
        let h = self.canonical().0;
        let mut out = [0u8; 32];
        // Pack 5 x 51-bit limbs into 256 bits little-endian
        let mut bitpos = 0usize;
        for limb in h {
            for b in 0..51 {
                if (limb >> b) & 1 == 1 {
                    out[bitpos / 8] |= 1 << (bitpos % 8);
                }
                bitpos += 1;
            }
        }
        out
    }

    fn from_bytes_255(bytes: &[u8; 32]) -> Fe {
        let mut limbs = [0u64; 5];
        let mut bitpos = 0usize;
        for limb in &mut limbs {
            for b in 0..51 {
                if bitpos < 255 && ((bytes[bitpos / 8] >> (bitpos % 8)) & 1) == 1 {
                    *limb |= 1u64 << b;
                }
                bitpos += 1;
            }
        }
        Fe(limbs)
    }

    /// Returns `x^((p - 5) / 8) = x^(2^252 - 3)`.
    fn pow22523(self) -> Fe {
        let mut t0 = self.sq();
        let mut t1 = t0.sq().sq();
        t1 = self.mul(t1);
        t0 = t0.mul(t1);
        t0 = t0.sq();
        t0 = t1.mul(t0);
        t1 = t0.sq();
        for _ in 1..5 {
            t1 = t1.sq();
        }
        t0 = t1.mul(t0);
        t1 = t0.sq();
        for _ in 1..10 {
            t1 = t1.sq();
        }
        t1 = t1.mul(t0);
        let mut t2 = t1.sq();
        for _ in 1..20 {
            t2 = t2.sq();
        }
        t1 = t2.mul(t1);
        t1 = t1.sq();
        for _ in 1..10 {
            t1 = t1.sq();
        }
        t0 = t1.mul(t0);
        t1 = t0.sq();
        for _ in 1..50 {
            t1 = t1.sq();
        }
        t1 = t1.mul(t0);
        t2 = t1.sq();
        for _ in 1..100 {
            t2 = t2.sq();
        }
        t1 = t2.mul(t1);
        t1 = t1.sq();
        for _ in 1..50 {
            t1 = t1.sq();
        }
        t0 = t1.mul(t0);
        t0 = t0.sq().sq();
        t0.mul(self)
    }
}

#[derive(Clone, Copy)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl Point {
    const IDENTITY: Point = Point {
        x: Fe::ZERO,
        y: Fe::ONE,
        z: Fe::ONE,
        t: Fe::ZERO,
    };

    fn base() -> Point {
        let x = Fe::from_bytes_255(&[
            0x1a, 0xd5, 0x25, 0x8f, 0x60, 0x2d, 0x56, 0xc9, 0xb2, 0xa7, 0x25, 0x95, 0x60, 0xc7,
            0x2c, 0x69, 0x5c, 0xdc, 0xd6, 0xfd, 0x31, 0xe2, 0xa4, 0xc0, 0xfe, 0x53, 0x6e, 0xcd,
            0xd3, 0x36, 0x69, 0x21,
        ]);
        let mut y_bytes = [0x66u8; 32];
        y_bytes[0] = 0x58;
        let y = Fe::from_bytes_255(&y_bytes);
        Point {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        }
    }

    fn add(self, o: Point) -> Point {
        let a = self.y.sub(self.x).mul(o.y.sub(o.x));
        let b = self.y.add(self.x).mul(o.y.add(o.x));
        let c = self.t.mul(Fe::d2()).mul(o.t);
        let d = self.z.add(self.z).mul(o.z);
        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);
        Point {
            x: e.mul(f),
            y: g.mul(h),
            z: f.mul(g),
            t: e.mul(h),
        }
    }

    fn double(self) -> Point {
        self.add(self)
    }

    fn scalar_mul(self, scalar: &[u8; 32]) -> Point {
        let mut acc = Point::IDENTITY;
        let mut base = self;
        for byte in scalar {
            for bit in 0..8 {
                if (byte >> bit) & 1 == 1 {
                    acc = acc.add(base);
                }
                base = base.double();
            }
        }
        acc
    }

    fn eq_projective(self, o: Point) -> bool {
        self.x.mul(o.z).eq(o.x.mul(self.z)) && self.y.mul(o.z).eq(o.y.mul(self.z))
    }

    fn encode(self) -> [u8; 32] {
        // Compute z^-1 using z^(p - 2): z^((p-5)/8)^8 * z^3?
        // Actually z^(p - 2) = (z^(2^252 - 3))^8 * z^3? Let's check:
        // (2^252 - 3)*8 + 3 = 2^255 - 24 + 3 = 2^255 - 21 = p - 2!
        let z_inv = self.z.pow22523().sq().sq().sq().mul(self.z.sq().mul(self.z));
        let x = self.x.mul(z_inv);
        let y = self.y.mul(z_inv);
        let mut out = y.to_bytes();
        out[31] |= (x.to_bytes()[0] & 1) << 7;
        out
    }

    fn decode(bytes: &[u8; 32]) -> Option<Point> {
        let x_sign = bytes[31] >> 7;
        let y = Fe::from_bytes_255(bytes);
        // Reject non-canonical y >= p
        let mut y_masked = *bytes;
        y_masked[31] &= 0x7f;
        if y.to_bytes() != y_masked {
            return None;
        }
        let y2 = y.sq();
        let u = y2.sub(Fe::ONE);
        let v = Fe::d().mul(y2).add(Fe::ONE);
        let v3 = v.sq().mul(v);
        let v7 = v3.sq().mul(v);
        let mut x = u.mul(v3).mul(u.mul(v7).pow22523());
        let vx2 = v.mul(x.sq());
        if !vx2.eq(u) {
            if vx2.eq(u.neg()) {
                x = x.mul(Fe::sqrtm1());
            } else {
                return None;
            }
        }
        if x.is_zero() && x_sign == 1 {
            return None;
        }
        if (x.to_bytes()[0] & 1) != x_sign {
            x = x.neg();
        }
        Some(Point {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        })
    }
}

/// Group order `L = 2^252 + 27742317777372353535851937790883648493` in little-endian `[u64; 4]`.
const L_LIMBS: [u64; 4] = [
    0x5812_631a_5cf5_d3ed,
    0x14de_f9de_a2f7_9cd6,
    0x0000_0000_0000_0000,
    0x1000_0000_0000_0000,
];

fn lt_u256(a: &[u64; 4], b: &[u64; 4]) -> bool {
    for i in (0..4).rev() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
    }
    false
}

fn sub_u256(a: &mut [u64; 4], b: &[u64; 4]) {
    let mut borrow = 0u128;
    for i in 0..4 {
        let diff = (a[i] as u128).wrapping_sub(b[i] as u128).wrapping_sub(borrow);
        a[i] = diff as u64;
        borrow = (diff >> 127) & 1;
    }
}

fn add_u256(a: &[u64; 4], b: &[u64; 4]) -> ([u64; 4], bool) {
    let mut out = [0u64; 4];
    let mut carry = 0u128;
    for i in 0..4 {
        let sum = (a[i] as u128) + (b[i] as u128) + carry;
        out[i] = sum as u64;
        carry = sum >> 64;
    }
    (out, carry != 0)
}

fn sc_is_canonical(s: &[u8; 32]) -> bool {
    let mut limbs = [0u64; 4];
    for i in 0..4 {
        limbs[i] = u64::from_le_bytes(s[i * 8..i * 8 + 8].try_into().unwrap());
    }
    lt_u256(&limbs, &L_LIMBS)
}

fn sc_reduce_512(s: &[u8; 64]) -> [u8; 32] {
    let mut acc = [0u64; 4];
    for byte_idx in (0..64).rev() {
        let byte = s[byte_idx];
        for bit in (0..8).rev() {
            let carry = acc[3] >> 63;
            acc[3] = (acc[3] << 1) | (acc[2] >> 63);
            acc[2] = (acc[2] << 1) | (acc[1] >> 63);
            acc[1] = (acc[1] << 1) | (acc[0] >> 63);
            acc[0] = (acc[0] << 1) | (((byte >> bit) & 1) as u64);
            if carry != 0 || !lt_u256(&acc, &L_LIMBS) {
                sub_u256(&mut acc, &L_LIMBS);
            }
        }
    }
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[i * 8..i * 8 + 8].copy_from_slice(&acc[i].to_le_bytes());
    }
    out
}

fn sc_muladd(a: &[u8; 32], b: &[u8; 32], c: &[u8; 32]) -> [u8; 32] {
    // Compute (a * b + c) mod L using 512-bit schoolbook product + sc_reduce_512
    let mut al = [0u64; 4];
    let mut bl = [0u64; 4];
    let mut cl = [0u64; 4];
    for i in 0..4 {
        al[i] = u64::from_le_bytes(a[i * 8..i * 8 + 8].try_into().unwrap());
        bl[i] = u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
        cl[i] = u64::from_le_bytes(c[i * 8..i * 8 + 8].try_into().unwrap());
    }
    let mut prod = [0u64; 8];
    for i in 0..4 {
        let mut carry = 0u128;
        for j in 0..4 {
            let v = (al[i] as u128) * (bl[j] as u128) + (prod[i + j] as u128) + carry;
            prod[i + j] = v as u64;
            carry = v >> 64;
        }
        prod[i + 4] += carry as u64;
    }
    let (low_sum, mut carry_bit) = add_u256(&[prod[0], prod[1], prod[2], prod[3]], &cl);
    prod[0] = low_sum[0];
    prod[1] = low_sum[1];
    prod[2] = low_sum[2];
    prod[3] = low_sum[3];
    for limb in &mut prod[4..8] {
        if !carry_bit {
            break;
        }
        let (next, c2) = limb.overflowing_add(1);
        *limb = next;
        carry_bit = c2;
    }
    let mut wide = [0u8; 64];
    for i in 0..8 {
        wide[i * 8..i * 8 + 8].copy_from_slice(&prod[i].to_le_bytes());
    }
    sc_reduce_512(&wide)
}

fn clamp_scalar(h_lo: &[u8]) -> [u8; 32] {
    let mut s = [0u8; 32];
    s.copy_from_slice(&h_lo[..32]);
    s[0] &= 248;
    s[31] &= 127;
    s[31] |= 64;
    s
}

/// Derive a public key (32 bytes) from a 32-byte Ed25519 private seed.
pub fn ed25519_public_from_seed(seed: &[u8; 32]) -> [u8; 32] {
    let h = sha512_parts(&[seed]);
    let a = clamp_scalar(&h[..32]);
    Point::base().scalar_mul(&a).encode()
}

/// Sign `msg` with a 32-byte Ed25519 private seed (RFC 8032).
pub fn ed25519_sign(seed: &[u8; 32], msg: &[u8]) -> [u8; 64] {
    let h = sha512_parts(&[seed]);
    let a = clamp_scalar(&h[..32]);
    let prefix = &h[32..64];
    let pk = Point::base().scalar_mul(&a).encode();

    let r_hash = sha512_parts(&[prefix, msg]);
    let r = sc_reduce_512(&r_hash);
    let r_point = Point::base().scalar_mul(&r).encode();

    let k_hash = sha512_parts(&[&r_point, &pk, msg]);
    let k = sc_reduce_512(&k_hash);

    // Note: `a` may be >= L, reduce or use sc_muladd (512-bit product handles unreduced `a`)
    let s = sc_muladd(&k, &a, &r);
    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&r_point);
    sig[32..].copy_from_slice(&s);
    sig
}

/// Verify an Ed25519 signature over `msg` against raw 32-byte `public_key` (RFC 8032 §5.1.7).
pub fn ed25519_verify(public_key: &[u8; 32], msg: &[u8], signature: &[u8; 64]) -> bool {
    let Some(a_point) = Point::decode(public_key) else {
        return false;
    };
    let r_bytes: [u8; 32] = signature[..32].try_into().unwrap();
    let s_bytes: [u8; 32] = signature[32..].try_into().unwrap();
    let Some(r_point) = Point::decode(&r_bytes) else {
        return false;
    };
    if !sc_is_canonical(&s_bytes) {
        return false;
    }
    let k_hash = sha512_parts(&[&r_bytes, public_key, msg]);
    let k = sc_reduce_512(&k_hash);

    let sb = Point::base().scalar_mul(&s_bytes);
    let ka = a_point.scalar_mul(&k);
    let rhs = r_point.add(ka);

    // Cofactor [8] multiplication per RFC 8032 §5.1.7
    let lhs8 = sb.double().double().double();
    let rhs8 = rhs.double().double().double();
    lhs8.eq_projective(rhs8)
}

/// Generate a deterministic `KeyPair` from a 32-byte seed (for tests / offline tooling).
pub fn generate_test_keypair(seed: [u8; 32]) -> KeyPair {
    let pub_bytes = ed25519_public_from_seed(&seed);
    let public_key = encode_base64(&pub_bytes);
    let d = encode_base64url(&seed);
    let x = encode_base64url(&pub_bytes);
    KeyPair {
        public_key,
        seed,
        private_jwk: PrivateJwk {
            kty: "OKP".into(),
            crv: "Ed25519".into(),
            d,
            x,
        },
    }
}

// ---------------------------------------------------------------- URL & manifest validation

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// `https:` only, or `http:` to `localhost` / `127.0.0.1` / `[::1]`.
pub fn assert_secure_url(u: &str) -> Result<(), UpdateError> {
    let Some((scheme, rest)) = u.split_once("://") else {
        return Err(UpdateError::new(
            UpdateErrorCode::InsecureUrl,
            "not a valid URL",
        ));
    };
    if scheme.is_empty()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
    {
        return Err(UpdateError::new(
            UpdateErrorCode::InsecureUrl,
            "not a valid URL",
        ));
    }
    let scheme_lower = scheme.to_ascii_lowercase();
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty()
        || authority.bytes().any(|b| b.is_ascii_whitespace())
        || rest.bytes().any(|b| b.is_ascii_whitespace())
    {
        return Err(UpdateError::new(
            UpdateErrorCode::InsecureUrl,
            "not a valid URL",
        ));
    }
    let host_part = authority.rsplit('@').next().unwrap_or(authority);
    let hostname = if host_part.starts_with('[') {
        let Some(end) = host_part.find(']') else {
            return Err(UpdateError::new(
                UpdateErrorCode::InsecureUrl,
                "not a valid URL",
            ));
        };
        let after = &host_part[end + 1..];
        if !after.is_empty() {
            let Some(port) = after.strip_prefix(':') else {
                return Err(UpdateError::new(
                    UpdateErrorCode::InsecureUrl,
                    "not a valid URL",
                ));
            };
            if port.is_empty()
                || !port.bytes().all(|b| b.is_ascii_digit())
                || port.parse::<u16>().is_err()
            {
                return Err(UpdateError::new(
                    UpdateErrorCode::InsecureUrl,
                    "not a valid URL",
                ));
            }
        }
        host_part[..=end].to_ascii_lowercase()
    } else if let Some((h, port)) = host_part.split_once(':') {
        if h.is_empty()
            || port.is_empty()
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u16>().is_err()
        {
            return Err(UpdateError::new(
                UpdateErrorCode::InsecureUrl,
                "not a valid URL",
            ));
        }
        h.to_ascii_lowercase()
    } else {
        host_part.to_ascii_lowercase()
    };

    let loopback = matches!(hostname.as_str(), "localhost" | "127.0.0.1" | "[::1]");
    if scheme_lower != "https" && !(scheme_lower == "http" && loopback) {
        return Err(UpdateError::new(
            UpdateErrorCode::InsecureUrl,
            format!("updates need an https URL (got {scheme_lower}://{hostname})"),
        ));
    }
    Ok(())
}

fn is_valid_iso_date(s: &str) -> bool {
    let s = s.trim();
    if s.len() < 10 {
        return false;
    }
    let b = s.as_bytes();
    if !(b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return false;
    }
    if s.len() == 10 {
        return true;
    }
    if b[10] != b'T' && b[10] != b't' && b[10] != b' ' {
        return false;
    }
    let rest = &s[11..];
    if rest.len() < 5 {
        return false;
    }
    let rb = rest.as_bytes();
    if !(rb[0..2].iter().all(u8::is_ascii_digit)
        && rb[2] == b':'
        && rb[3..5].iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    let hour: u32 = rest[0..2].parse().unwrap_or(99);
    let min: u32 = rest[3..5].parse().unwrap_or(99);
    if hour > 23 || min > 59 {
        return false;
    }
    let mut idx = 5;
    if idx < rb.len() && rb[idx] == b':' {
        if idx + 3 > rb.len() || !rb[idx + 1..idx + 3].iter().all(u8::is_ascii_digit) {
            return false;
        }
        let sec: u32 = rest[idx + 1..idx + 3].parse().unwrap_or(99);
        if sec > 60 {
            return false;
        }
        idx += 3;
        if idx < rb.len() && rb[idx] == b'.' {
            idx += 1;
            let start = idx;
            while idx < rb.len() && rb[idx].is_ascii_digit() {
                idx += 1;
            }
            if idx == start {
                return false;
            }
        }
    }
    let tz = &rest[idx..];
    if tz.is_empty() || tz == "Z" || tz == "z" {
        return true;
    }
    let tz_b = tz.as_bytes();
    if (tz_b[0] == b'+' || tz_b[0] == b'-')
        && ((tz_b.len() == 6
            && tz_b[1..3].iter().all(u8::is_ascii_digit)
            && tz_b[3] == b':'
            && tz_b[4..6].iter().all(u8::is_ascii_digit))
            || (tz_b.len() == 5 && tz_b[1..5].iter().all(u8::is_ascii_digit)))
    {
        return true;
    }
    false
}

fn is_valid_platform_tag(s: &str) -> bool {
    let Some((a, b)) = s.split_once('-') else {
        return false;
    };
    !a.is_empty()
        && !b.is_empty()
        && a.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && b.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

const KNOWN_FIELDS: &[&str] = &[
    "version",
    "releasedAt",
    "notes",
    "url",
    "sha256",
    "size",
    "minVersion",
    "platform",
    "signature",
];

/// Check shape and field values of a manifest (not signature).
pub fn validate_shape(raw: &Value) -> Result<Manifest, UpdateError> {
    let bad = |why: &str| -> UpdateError {
        UpdateError::new(
            UpdateErrorCode::Malformed,
            format!("bad update manifest: {why}"),
        )
    };
    let Some(m) = raw.as_object() else {
        return Err(bad("not an object"));
    };
    for k in m.keys() {
        if !KNOWN_FIELDS.contains(&k.as_str()) {
            return Err(bad(&format!("unknown field \"{k}\"")));
        }
    }
    let req_str = |k: &str| -> Result<String, UpdateError> {
        match m.get(k) {
            Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
            _ => Err(bad(&format!("\"{k}\" missing"))),
        }
    };

    let version = req_str("version")?;
    if parse_version(&version).is_none() {
        return Err(bad("version is not a version number"));
    }
    let released_at = req_str("releasedAt")?;
    if !is_valid_iso_date(&released_at) {
        return Err(bad("releasedAt is not a date"));
    }
    let Some(Value::String(notes)) = m.get("notes") else {
        return Err(bad("\"notes\" missing"));
    };
    let url = req_str("url")?;
    assert_secure_url(&url)?;
    let sha256 = req_str("sha256")?.to_ascii_lowercase();
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(bad("sha256 is not 64 hex digits"));
    }
    let size = match m.get("size") {
        Some(Value::Number(n)) => {
            if let Some(u) = n.as_u64()
                && u > 0
                && u <= MAX_SAFE_INTEGER
            {
                u
            } else if let Some(f) = n.as_f64()
                && f.is_finite()
                && f.fract() == 0.0
                && f > 0.0
                && f <= MAX_SAFE_INTEGER as f64
            {
                f as u64
            } else {
                return Err(bad("\"size\" is not a positive integer"));
            }
        }
        _ => return Err(bad("\"size\" is not a positive integer")),
    };
    let min_version = match m.get("minVersion") {
        None => None,
        Some(Value::String(mv)) if parse_version(mv).is_some() => Some(mv.clone()),
        _ => return Err(bad("minVersion is not a version number")),
    };
    let platform = match m.get("platform") {
        None => None,
        Some(Value::String(pl)) if is_valid_platform_tag(pl) => Some(pl.clone()),
        _ => return Err(bad("platform is not a platform name")),
    };
    let signature = req_str("signature")?;

    Ok(Manifest {
        version,
        released_at,
        notes: notes.clone(),
        url,
        sha256,
        size,
        min_version,
        platform,
        signature,
    })
}

/// Sign an [`UnsignedManifest`] with a 32-byte Ed25519 private seed.
pub fn sign_manifest_with_seed(
    m: &UnsignedManifest,
    seed: &[u8; 32],
) -> Result<Manifest, UpdateError> {
    let mut body_val = serde_json::to_value(UnsignedManifest {
        sha256: m.sha256.to_ascii_lowercase(),
        ..m.clone()
    })
    .map_err(|e| UpdateError::new(UpdateErrorCode::Malformed, e.to_string()))?;
    let bytes = canonical_bytes(&body_val);
    let sig = ed25519_sign(seed, &bytes);
    if let Value::Object(ref mut map) = body_val {
        map.insert("signature".into(), Value::String(encode_base64(&sig)));
    }
    validate_shape(&body_val)
}

/// Sign an [`UnsignedManifest`] with a [`PrivateJwk`].
pub fn sign_manifest_jwk(
    m: &UnsignedManifest,
    private_jwk: &PrivateJwk,
) -> Result<Manifest, UpdateError> {
    let seed_vec = decode_base64_flex(&private_jwk.d)
        .map_err(|()| UpdateError::new(UpdateErrorCode::NoKey, "invalid private JWK"))?;
    let seed: [u8; 32] = seed_vec
        .try_into()
        .map_err(|_| UpdateError::new(UpdateErrorCode::NoKey, "invalid private JWK seed length"))?;
    sign_manifest_with_seed(m, &seed)
}

/// Parse and verify a manifest: shape, then Ed25519 signature against base64 public key.
pub fn verify_manifest(raw: &Value, public_key_b64: &str) -> Result<Manifest, UpdateError> {
    if public_key_b64.is_empty() {
        return Err(UpdateError::new(
            UpdateErrorCode::NoKey,
            "this build has no update public key, so updates cannot be verified",
        ));
    }
    let m = validate_shape(raw)?;
    let pk_vec = decode_base64_flex(public_key_b64.trim()).unwrap_or_default();
    let pk: [u8; 32] = pk_vec.try_into().map_err(|_| {
        UpdateError::new(
            UpdateErrorCode::NoKey,
            "the update public key is not a 32-byte Ed25519 key",
        )
    })?;

    let sig_vec = decode_base64_flex(&m.signature).unwrap_or_default();
    let Ok(sig): Result<[u8; 64], _> = sig_vec.try_into() else {
        return Err(UpdateError::new(
            UpdateErrorCode::BadSignature,
            "the update manifest's signature is not valid",
        ));
    };
    let bytes = canonical_bytes(raw);
    if !ed25519_verify(&pk, &bytes, &sig) {
        return Err(UpdateError::new(
            UpdateErrorCode::BadSignature,
            "the update manifest's signature is not valid",
        ));
    }
    Ok(m)
}

// ---------------------------------------------------------------- state machine (`machine.ts`)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ErrorPhase {
    Check,
    Download,
    Install,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    #[serde(rename_all = "camelCase")]
    Available {
        manifest: Manifest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manual_only: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manual_reason: Option<String>,
    },
    Downloading {
        manifest: Manifest,
        received: u64,
        total: u64,
    },
    Ready {
        manifest: Manifest,
        file: String,
    },
    Installing {
        manifest: Manifest,
        file: String,
    },
    Error {
        phase: ErrorPhase,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manifest: Option<Manifest>,
    },
}

impl UpdateState {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Checking => "checking",
            Self::UpToDate => "up-to-date",
            Self::Available { .. } => "available",
            Self::Downloading { .. } => "downloading",
            Self::Ready { .. } => "ready",
            Self::Installing { .. } => "installing",
            Self::Error { .. } => "error",
        }
    }

    pub fn manifest(&self) -> Option<&Manifest> {
        match self {
            Self::Available { manifest, .. }
            | Self::Downloading { manifest, .. }
            | Self::Ready { manifest, .. }
            | Self::Installing { manifest, .. } => Some(manifest),
            Self::Error { manifest, .. } => manifest.as_ref(),
            Self::Idle | Self::Checking | Self::UpToDate => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckResult {
    UpToDate,
    Available,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastCheck {
    pub at: String,
    pub result: CheckResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateModel {
    pub state: UpdateState,
    pub install_on_exit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check: Option<LastCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateEvent {
    Check,
    Checked {
        at: String,
        manifest: Option<Manifest>,
        manual_only: bool,
        manual_reason: Option<String>,
    },
    CheckFailed {
        at: String,
        message: String,
        code: Option<String>,
    },
    Download,
    Progress {
        received: u64,
        total: u64,
    },
    Downloaded {
        file: String,
    },
    DownloadFailed {
        message: String,
        code: Option<String>,
    },
    Install,
    InstallFailed {
        message: String,
        code: Option<String>,
    },
    InstallOnExit {
        value: bool,
    },
    Dismiss,
}

pub fn initial_model(last_check: Option<LastCheck>) -> UpdateModel {
    UpdateModel {
        state: UpdateState::Idle,
        install_on_exit: false,
        last_check,
    }
}

/// Pure state machine transition (`reduce` in `core/src/update/machine.ts`).
pub fn reduce(m: &UpdateModel, e: UpdateEvent) -> UpdateModel {
    match e {
        UpdateEvent::Check => match m.state {
            UpdateState::Idle
            | UpdateState::UpToDate
            | UpdateState::Available { .. }
            | UpdateState::Error { .. } => UpdateModel {
                state: UpdateState::Checking,
                ..m.clone()
            },
            _ => m.clone(),
        },
        UpdateEvent::Checked {
            at,
            manifest,
            manual_only,
            manual_reason,
        } => {
            if !matches!(m.state, UpdateState::Checking) {
                return m.clone();
            }
            if let Some(mf) = manifest {
                let ver = mf.version.clone();
                UpdateModel {
                    state: UpdateState::Available {
                        manifest: mf,
                        manual_only: if manual_only { Some(true) } else { None },
                        manual_reason: if manual_only { manual_reason } else { None },
                    },
                    install_on_exit: m.install_on_exit,
                    last_check: Some(LastCheck {
                        at,
                        result: CheckResult::Available,
                        version: Some(ver),
                        message: None,
                    }),
                }
            } else {
                UpdateModel {
                    state: UpdateState::UpToDate,
                    install_on_exit: false,
                    last_check: Some(LastCheck {
                        at,
                        result: CheckResult::UpToDate,
                        version: None,
                        message: None,
                    }),
                }
            }
        }
        UpdateEvent::CheckFailed { at, message, code } => {
            if !matches!(m.state, UpdateState::Checking) {
                return m.clone();
            }
            UpdateModel {
                state: UpdateState::Error {
                    phase: ErrorPhase::Check,
                    message: message.clone(),
                    code,
                    manifest: None,
                },
                install_on_exit: m.install_on_exit,
                last_check: Some(LastCheck {
                    at,
                    result: CheckResult::Error,
                    version: None,
                    message: Some(message),
                }),
            }
        }
        UpdateEvent::Download => match &m.state {
            UpdateState::Available {
                manifest,
                manual_only,
                ..
            } if manual_only != &Some(true) => UpdateModel {
                state: UpdateState::Downloading {
                    total: manifest.size,
                    manifest: manifest.clone(),
                    received: 0,
                },
                ..m.clone()
            },
            UpdateState::Error {
                phase,
                manifest: Some(mf),
                ..
            } if *phase != ErrorPhase::Check => UpdateModel {
                state: UpdateState::Downloading {
                    total: mf.size,
                    manifest: mf.clone(),
                    received: 0,
                },
                ..m.clone()
            },
            _ => m.clone(),
        },
        UpdateEvent::Progress { received, total } => match &m.state {
            UpdateState::Downloading {
                manifest,
                total: cur_total,
                ..
            } => UpdateModel {
                state: UpdateState::Downloading {
                    manifest: manifest.clone(),
                    received,
                    total: if total > 0 { total } else { *cur_total },
                },
                ..m.clone()
            },
            _ => m.clone(),
        },
        UpdateEvent::Downloaded { file } => match &m.state {
            UpdateState::Downloading { manifest, .. } => UpdateModel {
                state: UpdateState::Ready {
                    manifest: manifest.clone(),
                    file,
                },
                ..m.clone()
            },
            _ => m.clone(),
        },
        UpdateEvent::DownloadFailed { message, code } => match &m.state {
            UpdateState::Downloading { manifest, .. } => UpdateModel {
                state: UpdateState::Error {
                    phase: ErrorPhase::Download,
                    message,
                    code,
                    manifest: Some(manifest.clone()),
                },
                ..m.clone()
            },
            _ => m.clone(),
        },
        UpdateEvent::Install => match &m.state {
            UpdateState::Ready { manifest, file } => UpdateModel {
                state: UpdateState::Installing {
                    manifest: manifest.clone(),
                    file: file.clone(),
                },
                ..m.clone()
            },
            _ => m.clone(),
        },
        UpdateEvent::InstallFailed { message, code } => match &m.state {
            UpdateState::Installing { manifest, .. } => UpdateModel {
                state: UpdateState::Error {
                    phase: ErrorPhase::Install,
                    message,
                    code,
                    manifest: Some(manifest.clone()),
                },
                install_on_exit: false,
                last_check: m.last_check.clone(),
            },
            _ => m.clone(),
        },
        UpdateEvent::InstallOnExit { value } => {
            if !value {
                if m.install_on_exit {
                    UpdateModel {
                        install_on_exit: false,
                        ..m.clone()
                    }
                } else {
                    m.clone()
                }
            } else if matches!(
                m.state,
                UpdateState::Available { .. }
                    | UpdateState::Downloading { .. }
                    | UpdateState::Ready { .. }
            ) {
                UpdateModel {
                    install_on_exit: true,
                    ..m.clone()
                }
            } else {
                m.clone()
            }
        }
        UpdateEvent::Dismiss => match &m.state {
            UpdateState::Error {
                phase,
                manifest: Some(mf),
                ..
            } if *phase != ErrorPhase::Check => UpdateModel {
                state: UpdateState::Available {
                    manifest: mf.clone(),
                    manual_only: None,
                    manual_reason: None,
                },
                ..m.clone()
            },
            UpdateState::Error { .. } => UpdateModel {
                state: UpdateState::Idle,
                ..m.clone()
            },
            _ => m.clone(),
        },
    }
}

/// Download file name for a manifest and platform (`installerName` parity).
pub fn installer_name(version: &str, url: &str, platform: UpdatePlatform) -> String {
    let v: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    match platform {
        UpdatePlatform::LinuxX64 => format!(".zinc-update-{v}.AppImage.download"),
        UpdatePlatform::DarwinArm64 | UpdatePlatform::DarwinX64 => {
            format!("zinc-update-{v}.app.zip")
        }
        UpdatePlatform::WinX64 => {
            let mut ext = "exe".to_owned();
            if let Some((_, rest)) = url.split_once("://")
                && let Some(slash) = rest.find('/')
            {
                let path = rest[slash..].split(['?', '#']).next().unwrap_or("");
                let lower = path.to_ascii_lowercase();
                for candidate in ["exe", "cmd", "bat"] {
                    if lower.ends_with(&format!(".{candidate}")) {
                        ext = candidate.to_owned();
                        break;
                    }
                }
            }
            format!("zotero-next-{v}-setup.{ext}")
        }
    }
}

fn version_of_download_name(f: &str) -> Option<&str> {
    let lower = f.to_ascii_lowercase();
    let trimmed = if lower.ends_with(".part") {
        &f[..f.len() - 5]
    } else {
        f
    };
    let t_lower = trimmed.to_ascii_lowercase();
    if t_lower.starts_with("zotero-next-") {
        for suf in ["-setup.exe", "-setup.cmd", "-setup.bat"] {
            if t_lower.ends_with(suf) && trimmed.len() > "zotero-next-".len() + suf.len() {
                return Some(&trimmed["zotero-next-".len()..trimmed.len() - suf.len()]);
            }
        }
    }
    if t_lower.starts_with(".zinc-update-")
        && t_lower.ends_with(".appimage.download")
        && trimmed.len() > ".zinc-update-".len() + ".appimage.download".len()
    {
        return Some(
            &trimmed[".zinc-update-".len()..trimmed.len() - ".appimage.download".len()],
        );
    }
    if t_lower.starts_with("zinc-update-")
        && t_lower.ends_with(".app.zip")
        && trimmed.len() > "zinc-update-".len() + ".app.zip".len()
    {
        return Some(&trimmed["zinc-update-".len()..trimmed.len() - ".app.zip".len()]);
    }
    None
}

/// Which files in the updates folder to delete (`planCleanup` parity).
pub fn plan_cleanup(files: &[String], keep: &[String], current: Option<&str>) -> Vec<String> {
    let mut keep_set = HashSet::new();
    for n in keep {
        let lower = n.to_ascii_lowercase();
        keep_set.insert(format!("{lower}.part"));
        keep_set.insert(lower);
    }
    files
        .iter()
        .filter(|f| {
            let Some(v) = version_of_download_name(f) else {
                return false;
            };
            if keep_set.contains(&f.to_ascii_lowercase()) {
                return false;
            }
            if !keep.is_empty() || current.is_none() {
                return true;
            }
            let cur = current.unwrap();
            !is_newer(v, cur)
        })
        .cloned()
        .collect()
}

// ---------------------------------------------------------------- updater (`updater.ts`)

const MAX_MANIFEST: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSettings {
    pub enabled: bool,
    pub auto_download: bool,
    pub feed_url: String,
}

/// OS side of the updater (`UpdateEnv` in `core/src/update/updater.ts`).
pub trait UpdateEnv {
    fn updates_dir(&self) -> &str;
    fn pid(&self) -> u32;
    fn fetch_text(&self, url: &str, max_bytes: usize) -> Result<String, UpdateError>;
    fn download(
        &self,
        url: &str,
        dest: &str,
        offset: u64,
        max_bytes: Option<u64>,
        on_progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), UpdateError>;
    fn file_size(&self, path: &str) -> Option<u64>;
    fn sha256(&self, path: &str) -> Result<String, UpdateError>;
    fn rename(&self, from: &str, to: &str) -> Result<(), UpdateError>;
    fn remove(&self, path: &str) -> Result<(), UpdateError>;
    fn list(&self, dir: &str) -> Vec<String>;
    fn run_installer(&self, file: &str, args: &[String]) -> Result<(), UpdateError>;
    fn exit(&self, code: i32);
    fn replace(&self) -> Option<&dyn SelfReplace> {
        None
    }
}

/// Build silent installer CLI arguments (`installerArgs` parity).
pub fn installer_args(
    pid: u32,
    file: &str,
    relaunch: bool,
    override_json: Option<&str>,
) -> Vec<String> {
    if let Some(raw) = override_json
        && !raw.is_empty()
        && let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw)
        && arr.iter().all(Value::is_string)
    {
        let pid_s = pid.to_string();
        return arr
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .map(|s| s.replace("{pid}", &pid_s).replace("{file}", file))
            .collect();
    }
    let mut args = vec![
        "/VERYSILENT".to_owned(),
        "/SUPPRESSMSGBOXES".to_owned(),
        "/NORESTART".to_owned(),
    ];
    if relaunch {
        args.push("/ZNRELAUNCH".to_owned());
    }
    args
}

/// Updater controller coordinating manifest checks, resumable verified downloads,
/// cleanup, install-now, and install-on-exit.
pub struct Updater<'a> {
    current_version: String,
    public_key: String,
    settings: Box<dyn Fn() -> UpdateSettings + 'a>,
    env: &'a dyn UpdateEnv,
    clock: Option<&'a dyn Clock>,
    prepare_exit: Option<Box<dyn FnMut() -> Result<(), UpdateError> + 'a>>,
    on_change: Option<Box<dyn FnMut(&UpdateModel) + 'a>>,
    model: UpdateModel,
    started: bool,
    exit_verified: bool,
    installer_args_override: Option<String>,
}

impl<'a> Updater<'a> {
    pub fn new(
        current_version: impl Into<String>,
        public_key: impl Into<String>,
        settings: impl Fn() -> UpdateSettings + 'a,
        env: &'a dyn UpdateEnv,
    ) -> Self {
        Self {
            current_version: current_version.into(),
            public_key: public_key.into(),
            settings: Box::new(settings),
            env,
            clock: None,
            prepare_exit: None,
            on_change: None,
            model: initial_model(None),
            started: false,
            exit_verified: false,
            installer_args_override: None,
        }
    }

    pub fn with_clock(mut self, clock: &'a dyn Clock) -> Self {
        self.clock = Some(clock);
        self
    }

    pub fn with_last_check(mut self, last_check: Option<LastCheck>) -> Self {
        self.model = initial_model(last_check);
        self
    }

    pub fn with_prepare_exit(
        mut self,
        f: impl FnMut() -> Result<(), UpdateError> + 'a,
    ) -> Self {
        self.prepare_exit = Some(Box::new(f));
        self
    }

    pub fn with_on_change(mut self, f: impl FnMut(&UpdateModel) + 'a) -> Self {
        self.on_change = Some(Box::new(f));
        self
    }

    pub fn with_installer_args_override(mut self, raw: Option<String>) -> Self {
        self.installer_args_override = raw;
        self
    }

    pub fn model(&self) -> &UpdateModel {
        &self.model
    }

    fn now_iso(&self) -> String {
        if let Some(c) = self.clock {
            return c.now_iso();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            zn_db::db::keys::now_iso()
        }
        #[cfg(target_arch = "wasm32")]
        {
            "1970-01-01T00:00:00Z".to_owned()
        }
    }

    fn dispatch(&mut self, e: UpdateEvent) -> &UpdateModel {
        let next = reduce(&self.model, e);
        if next != self.model {
            self.model = next;
            if let Some(ref mut cb) = self.on_change {
                cb(&self.model);
            }
        }
        &self.model
    }

    fn platform(&self) -> UpdatePlatform {
        self.env
            .replace()
            .map(|r| r.platform())
            .unwrap_or(UpdatePlatform::WinX64)
    }

    fn download_dir(&self) -> String {
        self.env
            .replace()
            .and_then(|r| r.download_dir())
            .unwrap_or_else(|| self.env.updates_dir())
            .replace('\\', "/")
    }

    fn target(&self, m: &Manifest) -> String {
        format!(
            "{}/{}",
            self.download_dir().trim_end_matches('/'),
            installer_name(&m.version, &m.url, self.platform())
        )
    }

    fn verify_file(&self, file: &str, m: &Manifest) -> Result<(), UpdateError> {
        let size = self.env.file_size(file);
        if size != Some(m.size) {
            return Err(UpdateError::new(
                UpdateErrorCode::SizeMismatch,
                format!(
                    "the installer is {} bytes, the manifest says {}",
                    size.unwrap_or(0),
                    m.size
                ),
            ));
        }
        if self.env.sha256(file)?.to_ascii_lowercase() != m.sha256 {
            return Err(UpdateError::new(
                UpdateErrorCode::HashMismatch,
                "the installer's SHA-256 does not match the manifest",
            ));
        }
        Ok(())
    }

    pub fn cleanup(&self) -> Vec<String> {
        let s = &self.model.state;
        let keep: Vec<String> = s
            .manifest()
            .map(|m| vec![installer_name(&m.version, &m.url, self.platform())])
            .unwrap_or_default();
        let dir = self.download_dir();
        let files = self.env.list(&dir);
        let gone = plan_cleanup(&files, &keep, Some(&self.current_version));
        for f in &gone {
            let _ = self.env.remove(&format!("{}/{f}", dir.trim_end_matches('/')));
        }
        if !matches!(
            s,
            UpdateState::Ready { .. } | UpdateState::Installing { .. }
        ) && let Some(r) = self.env.replace()
        {
            r.cleanup_stale();
        }
        gone
    }

    pub fn check(&mut self, manual: bool) -> &UpdateModel {
        let s = (self.settings)();
        if !manual && !s.enabled {
            return &self.model;
        }
        if matches!(
            self.model.state,
            UpdateState::Checking
                | UpdateState::Downloading { .. }
                | UpdateState::Installing { .. }
                | UpdateState::Ready { .. }
        ) {
            return &self.model;
        }
        let at = self.now_iso();
        if s.feed_url.trim().is_empty() {
            if manual {
                self.dispatch(UpdateEvent::Check);
                self.dispatch(UpdateEvent::CheckFailed {
                    at,
                    message: "No update feed is configured.".into(),
                    code: Some("no-feed".into()),
                });
            }
            return &self.model;
        }
        if parse_version(&self.current_version).is_none() {
            if manual {
                self.dispatch(UpdateEvent::Check);
                self.dispatch(UpdateEvent::CheckFailed {
                    at,
                    message: "This is a development build; it is not updated automatically.".into(),
                    code: Some("disabled".into()),
                });
            }
            return &self.model;
        }

        self.dispatch(UpdateEvent::Check);
        let res = (|| -> Result<(Option<Manifest>, bool, Option<String>), UpdateError> {
            if self.public_key.is_empty() {
                return Err(UpdateError::new(
                    UpdateErrorCode::NoKey,
                    "This build has no update public key, so updates cannot be verified.",
                ));
            }
            let url = feed_url_for(s.feed_url.trim(), self.platform());
            let text = self.env.fetch_text(&url, MAX_MANIFEST)?;
            let json: Value = serde_json::from_str(&text)
                .map_err(|_| UpdateError::new(UpdateErrorCode::Malformed, "bad update manifest: not JSON"))?;
            let m = verify_manifest(&json, &self.public_key)?;
            let m_plat = manifest_platform(m.platform.as_deref());
            let my_plat = self.platform().as_str();
            if m_plat != my_plat {
                return Err(UpdateError::new(
                    UpdateErrorCode::WrongPlatform,
                    format!("the update feed offers a {m_plat} build, but this is {my_plat}"),
                ));
            }
            let newer = is_newer(&m.version, &self.current_version);
            let mut manual_only = newer
                && m.min_version
                    .as_deref()
                    .is_some_and(|mv| compare_versions(&self.current_version, mv).is_ok_and(|c| c < 0));
            let mut manual_reason = None;
            if newer
                && !manual_only
                && let Some(r) = self.env.replace()
            {
                manual_reason = r.manual_reason();
                manual_only = manual_reason.is_some();
            }
            Ok((if newer { Some(m) } else { None }, manual_only, manual_reason))
        })();

        match res {
            Ok((manifest, manual_only, manual_reason)) => {
                self.dispatch(UpdateEvent::Checked {
                    at,
                    manifest,
                    manual_only,
                    manual_reason,
                });
                let _ = self.cleanup();
                if s.auto_download
                    && matches!(
                        self.model.state,
                        UpdateState::Available {
                            manual_only: None,
                            ..
                        }
                    )
                {
                    self.download_inner();
                }
            }
            Err(e) => {
                self.dispatch(UpdateEvent::CheckFailed {
                    at,
                    message: e.message,
                    code: Some(e.code.as_str().to_owned()),
                });
            }
        }
        &self.model
    }

    fn download_inner(&mut self) {
        self.dispatch(UpdateEvent::Download);
        let m = match &self.model.state {
            UpdateState::Downloading { manifest, .. } => manifest.clone(),
            _ => return,
        };
        let final_path = self.target(&m);
        let part_path = format!("{final_path}.part");

        if self.env.file_size(&final_path).is_some() {
            if self.verify_file(&final_path, &m).is_ok() {
                self.dispatch(UpdateEvent::Downloaded { file: final_path });
                return;
            }
            let _ = self.env.remove(&final_path);
        }

        let res = (|| -> Result<(), UpdateError> {
            for attempt in 0..2 {
                let mut offset = self.env.file_size(&part_path).unwrap_or(0);
                if offset > m.size {
                    let _ = self.env.remove(&part_path);
                    offset = 0;
                }
                if offset < m.size {
                    let mut progress_events: Vec<(u64, u64)> = Vec::new();
                    self.env.download(
                        &m.url,
                        &part_path,
                        offset,
                        Some(m.size),
                        &mut |r, t| {
                            progress_events.push((r, if t > 0 { t } else { m.size }));
                        },
                    )?;
                    for (r, t) in progress_events {
                        self.dispatch(UpdateEvent::Progress {
                            received: r,
                            total: t,
                        });
                    }
                }
                match self.verify_file(&part_path, &m) {
                    Ok(()) => {}
                    Err(e) => {
                        let _ = self.env.remove(&part_path);
                        if offset > 0 && attempt == 0 {
                            continue;
                        }
                        return Err(e);
                    }
                }
                self.env.rename(&part_path, &final_path)?;
                self.dispatch(UpdateEvent::Downloaded {
                    file: final_path.clone(),
                });
                return Ok(());
            }
            Ok(())
        })();

        if let Err(e) = res {
            self.dispatch(UpdateEvent::DownloadFailed {
                message: e.message,
                code: Some(e.code.as_str().to_owned()),
            });
        }
    }

    pub fn download(&mut self) -> &UpdateModel {
        let can = match &self.model.state {
            UpdateState::Available { manual_only, .. } => *manual_only != Some(true),
            UpdateState::Error {
                phase,
                manifest: Some(_),
                ..
            } => *phase != ErrorPhase::Check,
            _ => false,
        };
        if !can {
            return &self.model;
        }
        self.download_inner();
        &self.model
    }

    pub fn install_now(&mut self) -> &UpdateModel {
        if matches!(
            self.model.state,
            UpdateState::Available { .. } | UpdateState::Error { .. }
        ) {
            self.download();
        }
        let (manifest, file) = match &self.model.state {
            UpdateState::Ready { manifest, file } if !self.started => {
                (manifest.clone(), file.clone())
            }
            _ => return &self.model,
        };

        let verify_res = (|| -> Result<(), UpdateError> {
            self.verify_file(&file, &manifest)?;
            if let Some(r) = self.env.replace() {
                r.prepare(&file, &manifest)?;
            }
            Ok(())
        })();
        if let Err(e) = verify_res {
            let _ = self.env.remove(&file);
            self.dispatch(UpdateEvent::Install);
            self.dispatch(UpdateEvent::InstallFailed {
                message: e.message,
                code: Some(e.code.as_str().to_owned()),
            });
            return &self.model;
        }

        self.dispatch(UpdateEvent::Install);
        let run_res = (|| -> Result<(), UpdateError> {
            if let Some(ref mut prep) = self.prepare_exit {
                prep()?;
            }
            self.started = true;
            if let Some(r) = self.env.replace() {
                r.apply(&file, true, self.env.pid())?;
            } else {
                let args = installer_args(
                    self.env.pid(),
                    &file,
                    true,
                    self.installer_args_override.as_deref(),
                );
                self.env.run_installer(&file, &args)?;
            }
            Ok(())
        })();

        if let Err(e) = run_res {
            self.started = false;
            self.dispatch(UpdateEvent::InstallFailed {
                message: format!("Could not start the installer: {}", e.message),
                code: Some("installer".into()),
            });
            return &self.model;
        }
        self.env.exit(0);
        &self.model
    }

    pub fn set_install_on_exit(&mut self, value: bool) -> &UpdateModel {
        self.dispatch(UpdateEvent::InstallOnExit { value });
        if value
            && self.model.install_on_exit
            && matches!(self.model.state, UpdateState::Available { .. })
        {
            self.download();
        }
        &self.model
    }

    pub fn prepare_for_exit(&mut self) {
        self.exit_verified = false;
        let (file, manifest) = match &self.model.state {
            UpdateState::Ready { file, manifest }
                if self.model.install_on_exit && !self.started =>
            {
                (file.clone(), manifest.clone())
            }
            _ => return,
        };
        if self.verify_file(&file, &manifest).is_err() {
            return;
        }
        if let Some(r) = self.env.replace()
            && r.prepare(&file, &manifest).is_err()
        {
            return;
        }
        self.exit_verified = true;
    }

    pub fn on_exit(&mut self, code: i32) {
        let (file, _manifest) = match &self.model.state {
            UpdateState::Ready { file, manifest }
                if !self.started
                    && code == 0
                    && self.model.install_on_exit
                    && self.exit_verified =>
            {
                (file.clone(), manifest.clone())
            }
            _ => return,
        };
        self.started = true;
        if let Some(r) = self.env.replace() {
            let _ = r.apply(&file, false, self.env.pid());
            return;
        }
        let args = installer_args(
            self.env.pid(),
            &file,
            false,
            self.installer_args_override.as_deref(),
        );
        let _ = self.env.run_installer(&file, &args);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_db::files::storage::Sha256;
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    fn sha256_hex(b: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(b);
        h.finalize_hex()
    }

    fn hex_to_bytes(h: &str) -> Vec<u8> {
        (0..h.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn rfc8032_ed25519_test_vectors() {
        // RFC 8032 Section 7.1 TEST 1 (empty message)
        let sk1: [u8; 32] = hex_to_bytes(
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        )
        .try_into()
        .unwrap();
        let pk1: [u8; 32] = hex_to_bytes(
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        )
        .try_into()
        .unwrap();
        let sig1: [u8; 64] = hex_to_bytes(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        )
        .try_into()
        .unwrap();
        assert_eq!(ed25519_public_from_seed(&sk1), pk1);
        assert_eq!(ed25519_sign(&sk1, b""), sig1);
        assert!(ed25519_verify(&pk1, b"", &sig1));
        assert!(!ed25519_verify(&pk1, b"x", &sig1));

        // RFC 8032 Section 7.1 TEST 3 (2-byte message 0xaf 0x82)
        let sk3: [u8; 32] = hex_to_bytes(
            "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
        )
        .try_into()
        .unwrap();
        let pk3: [u8; 32] = hex_to_bytes(
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
        )
        .try_into()
        .unwrap();
        let sig3: [u8; 64] = hex_to_bytes(
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
             18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
        )
        .try_into()
        .unwrap();
        assert_eq!(ed25519_public_from_seed(&sk3), pk3);
        assert_eq!(ed25519_sign(&sk3, &[0xaf, 0x82]), sig3);
        assert!(ed25519_verify(&pk3, &[0xaf, 0x82], &sig3));
    }

    #[test]
    fn manifest_signature_canonical_and_tamper_checks() {
        let kp = generate_test_keypair([42u8; 32]);
        let base = UnsignedManifest {
            version: "0.2.0+1a2b3c4d-20261201".into(),
            released_at: "2026-12-01T09:00:00Z".into(),
            notes: "# 0.2.0\n- faster\n- café ☕".into(),
            url: "https://example.org/rel/zotero-next-0.2.0-setup.exe".into(),
            sha256: "ab".repeat(32),
            size: 1234,
            min_version: None,
            platform: None,
        };
        let m = sign_manifest_jwk(&base, &kp.private_jwk).unwrap();
        let val = serde_json::to_value(&m).unwrap();
        let ok = verify_manifest(&val, &kp.public_key).unwrap();
        assert_eq!(ok.version, base.version);
        assert_eq!(public_key_of_jwk(&kp.private_jwk.x).unwrap(), kp.public_key);

        // Reverse key order produces identical canonical bytes and still verifies
        let mut rev = Map::new();
        for (k, v) in val.as_object().unwrap().iter().rev() {
            rev.insert(k.clone(), v.clone());
        }
        let rev_val = Value::Object(rev);
        assert_eq!(canonical_bytes(&rev_val), canonical_bytes(&val));
        assert_eq!(
            verify_manifest(&rev_val, &kp.public_key).unwrap().sha256,
            base.sha256
        );

        // Optional minVersion is signed
        let m_min = sign_manifest_with_seed(
            &UnsignedManifest {
                min_version: Some("0.1.0".into()),
                ..base.clone()
            },
            &kp.seed,
        )
        .unwrap();
        let mut m_min_val = serde_json::to_value(&m_min).unwrap();
        assert_eq!(
            verify_manifest(&m_min_val, &kp.public_key)
                .unwrap()
                .min_version
                .as_deref(),
            Some("0.1.0")
        );
        m_min_val.as_object_mut().unwrap().remove("minVersion");
        assert_eq!(
            verify_manifest(&m_min_val, &kp.public_key)
                .unwrap_err()
                .code,
            UpdateErrorCode::BadSignature
        );

        // Different key rejected
        let other = generate_test_keypair([99u8; 32]);
        assert_eq!(
            verify_manifest(&val, &other.public_key).unwrap_err().code,
            UpdateErrorCode::BadSignature
        );

        // Tampered fields rejected
        for (field, new_v) in [
            ("url", json!("https://evil.example/setup.exe")),
            ("sha256", json!("cd".repeat(32))),
            ("size", json!(1235)),
            ("version", json!("9.9.9")),
            ("notes", json!(format!("{} ", base.notes))),
            ("releasedAt", json!("2027-01-01T00:00:00Z")),
        ] {
            let mut tampered = val.clone();
            tampered.as_object_mut().unwrap().insert(field.into(), new_v);
            assert_eq!(
                verify_manifest(&tampered, &kp.public_key).unwrap_err().code,
                UpdateErrorCode::BadSignature
            );
        }

        // Bad keys / malformed / insecure URLs
        assert_eq!(verify_manifest(&val, "").unwrap_err().code, UpdateErrorCode::NoKey);
        assert_eq!(
            verify_manifest(&val, "AAAA").unwrap_err().code,
            UpdateErrorCode::NoKey
        );
        let mut extra = val.clone();
        extra.as_object_mut().unwrap().insert("extra".into(), json!(1));
        assert_eq!(
            verify_manifest(&extra, &kp.public_key).unwrap_err().code,
            UpdateErrorCode::Malformed
        );
        assert_eq!(
            sign_manifest_with_seed(
                &UnsignedManifest {
                    url: "http://example.org/a.exe".into(),
                    ..base.clone()
                },
                &kp.seed
            )
            .unwrap_err()
            .code,
            UpdateErrorCode::InsecureUrl
        );
        assert!(
            sign_manifest_with_seed(
                &UnsignedManifest {
                    url: "http://127.0.0.1:1234/a.exe".into(),
                    ..base
                },
                &kp.seed
            )
            .is_ok()
        );
    }

    #[test]
    fn state_machine_and_cleanup_plan() {
        let mk_m = |ver: &str| Manifest {
            version: ver.into(),
            released_at: "x".into(),
            notes: "".into(),
            url: "https://e.org/a.exe".into(),
            sha256: "a".repeat(64),
            size: 10,
            min_version: None,
            platform: None,
            signature: "s".into(),
        };
        let mut s = initial_model(None);
        s = reduce(&s, UpdateEvent::Check);
        assert_eq!(s.state.kind_name(), "checking");
        s = reduce(
            &s,
            UpdateEvent::Checked {
                at: "t1".into(),
                manifest: Some(mk_m("0.2.0")),
                manual_only: false,
                manual_reason: None,
            },
        );
        assert_eq!(s.state.kind_name(), "available");
        s = reduce(&s, UpdateEvent::Download);
        assert!(matches!(
            s.state,
            UpdateState::Downloading {
                received: 0,
                total: 10,
                ..
            }
        ));
        s = reduce(
            &s,
            UpdateEvent::Progress {
                received: 5,
                total: 10,
            },
        );
        s = reduce(&s, UpdateEvent::Downloaded { file: "f".into() });
        assert_eq!(s.state.kind_name(), "ready");
        s = reduce(&s, UpdateEvent::Install);
        assert_eq!(s.state.kind_name(), "installing");

        // Ignored events on idle
        let idle = initial_model(None);
        assert_eq!(reduce(&idle, UpdateEvent::Download), idle);
        assert_eq!(reduce(&idle, UpdateEvent::Dismiss), idle);

        // manualOnly cannot download
        let man = reduce(
            &reduce(&initial_model(None), UpdateEvent::Check),
            UpdateEvent::Checked {
                at: "t".into(),
                manifest: Some(mk_m("0.2.0")),
                manual_only: true,
                manual_reason: Some("old".into()),
            },
        );
        assert_eq!(reduce(&man, UpdateEvent::Download), man);

        // cleanup plan
        let keep = installer_name("0.3.0+abc12345-20261201", "https://e.org/a.exe", UpdatePlatform::WinX64);
        assert_eq!(keep, "zotero-next-0.3.0+abc12345-20261201-setup.exe");
        let files = vec![
            "zotero-next-0.1.0-setup.exe".into(),
            "zotero-next-0.2.0-setup.exe.part".into(),
            keep.clone(),
            format!("{keep}.part"),
            "notes.txt".into(),
            "library.sqlite".into(),
            "other-setup.exe".into(),
        ];
        let mut gone = plan_cleanup(&files, &[keep.clone()], None);
        gone.sort();
        assert_eq!(
            gone,
            vec![
                "zotero-next-0.1.0-setup.exe",
                "zotero-next-0.2.0-setup.exe.part",
            ]
        );
        let mut startup_gone = plan_cleanup(
            &[
                "zotero-next-0.1.0-setup.exe".into(),
                "zotero-next-0.2.0-setup.exe.part".into(),
                "zotero-next-0.0.5+abc12345-20260101-setup.exe".into(),
            ],
            &[],
            Some("0.1.0+aaaaaaaa-20261106"),
        );
        startup_gone.sort();
        assert_eq!(
            startup_gone,
            vec![
                "zotero-next-0.0.5+abc12345-20260101-setup.exe",
                "zotero-next-0.1.0-setup.exe",
            ]
        );
    }

    #[test]
    fn updater_end_to_end_check_resume_verify_and_install() {
        struct FakeUpdateEnv {
            dir: String,
            feed: RefCell<String>,
            served: RefCell<Vec<u8>>,
            files: RefCell<BTreeMap<String, Vec<u8>>>,
            fetch_calls: RefCell<Vec<String>>,
            download_offsets: RefCell<Vec<u64>>,
            installer_calls: RefCell<Vec<(String, Vec<String>)>>,
            exits: RefCell<Vec<i32>>,
            fail_installer: bool,
        }

        impl UpdateEnv for FakeUpdateEnv {
            fn updates_dir(&self) -> &str {
                &self.dir
            }
            fn pid(&self) -> u32 {
                4242
            }
            fn fetch_text(&self, url: &str, _max_bytes: usize) -> Result<String, UpdateError> {
                self.fetch_calls.borrow_mut().push(url.to_owned());
                Ok(self.feed.borrow().clone())
            }
            fn download(
                &self,
                _url: &str,
                dest: &str,
                offset: u64,
                _max_bytes: Option<u64>,
                on_progress: &mut dyn FnMut(u64, u64),
            ) -> Result<(), UpdateError> {
                self.download_offsets.borrow_mut().push(offset);
                let body = self.served.borrow();
                let off = offset as usize;
                let mut next = if off > 0 {
                    self.files.borrow().get(dest).cloned().unwrap_or_default()
                } else {
                    Vec::new()
                };
                if off < body.len() {
                    next.extend_from_slice(&body[off..]);
                }
                let len = next.len() as u64;
                self.files.borrow_mut().insert(dest.to_owned(), next);
                on_progress(len, body.len() as u64);
                Ok(())
            }
            fn file_size(&self, path: &str) -> Option<u64> {
                self.files.borrow().get(path).map(|v| v.len() as u64)
            }
            fn sha256(&self, path: &str) -> Result<String, UpdateError> {
                let b = self
                    .files
                    .borrow()
                    .get(path)
                    .cloned()
                    .ok_or_else(|| UpdateError::new(UpdateErrorCode::HashMismatch, "ENOENT"))?;
                Ok(sha256_hex(&b))
            }
            fn rename(&self, from: &str, to: &str) -> Result<(), UpdateError> {
                let v = self.files.borrow_mut().remove(from).unwrap();
                self.files.borrow_mut().insert(to.to_owned(), v);
                Ok(())
            }
            fn remove(&self, path: &str) -> Result<(), UpdateError> {
                self.files.borrow_mut().remove(path);
                Ok(())
            }
            fn list(&self, dir: &str) -> Vec<String> {
                let prefix = format!("{dir}/");
                self.files
                    .borrow()
                    .keys()
                    .filter_map(|k| k.strip_prefix(&prefix).map(str::to_owned))
                    .collect()
            }
            fn run_installer(&self, file: &str, args: &[String]) -> Result<(), UpdateError> {
                if self.fail_installer {
                    return Err(UpdateError::new(UpdateErrorCode::Installer, "EACCES"));
                }
                self.installer_calls
                    .borrow_mut()
                    .push((file.to_owned(), args.to_vec()));
                Ok(())
            }
            fn exit(&self, code: i32) {
                self.exits.borrow_mut().push(code);
            }
        }

        let kp = generate_test_keypair([11u8; 32]);
        let installer_bytes: Vec<u8> = (0..5000).map(|i| ((i * 7 + 3) % 251) as u8).collect();
        let m = sign_manifest_with_seed(
            &UnsignedManifest {
                version: "0.2.0".into(),
                released_at: "2026-12-01T09:00:00Z".into(),
                notes: "notes".into(),
                url: "https://example.org/zotero-next-setup.exe".into(),
                sha256: sha256_hex(&installer_bytes),
                size: installer_bytes.len() as u64,
                min_version: None,
                platform: None,
            },
            &kp.seed,
        )
        .unwrap();

        let env = FakeUpdateEnv {
            dir: "C:/fake/updates".into(),
            feed: RefCell::new(serde_json::to_string(&m).unwrap()),
            served: RefCell::new(installer_bytes.clone()),
            files: RefCell::new(BTreeMap::from([(
                "C:/fake/updates/zotero-next-0.2.0-setup.exe.part".into(),
                vec![9u8; 1200], // corrupt partial download -> retries from 0
            )])),
            fetch_calls: RefCell::new(Vec::new()),
            download_offsets: RefCell::new(Vec::new()),
            installer_calls: RefCell::new(Vec::new()),
            exits: RefCell::new(Vec::new()),
            fail_installer: false,
        };

        let mut u = Updater::new(
            "0.1.0+b7cd9fc4-20261106",
            &kp.public_key,
            || UpdateSettings {
                enabled: true,
                auto_download: true,
                feed_url: "https://example.org/latest.json".into(),
            },
            &env,
        );
        u.check(false);
        assert_eq!(u.model().state.kind_name(), "ready");
        assert_eq!(*env.download_offsets.borrow(), vec![1200, 0]);

        u.install_now();
        assert_eq!(env.installer_calls.borrow().len(), 1);
        assert_eq!(
            env.installer_calls.borrow()[0].1,
            vec![
                "/VERYSILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                "/ZNRELAUNCH"
            ]
        );
        assert_eq!(*env.exits.borrow(), vec![0]);

        // installer_args override & placeholders
        assert_eq!(
            installer_args(
                7,
                "C:/x.exe",
                false,
                Some(r#"["--silent","--pid={pid}","--file={file}"]"#)
            ),
            vec!["--silent", "--pid=7", "--file=C:/x.exe"]
        );
    }
}
