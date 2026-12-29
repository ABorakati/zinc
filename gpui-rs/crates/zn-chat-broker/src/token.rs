//! Cryptographic identifiers, redacted bearer tokens, and host authority tokens.
//!
//! Neither [`SessionToken`] nor [`HostAuthority`] implements `Display` or leaks
//! raw secret bytes in `Debug`. All secret comparisons run in constant time.

use std::fmt;

use getrandom::fill as getrandom_fill;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::BrokerError;

/// Constant-time equality comparison for secret bytes.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

pub(crate) fn random_hex(prefix: &str, bytes_len: usize) -> Result<String, BrokerError> {
    let mut buf = vec![0u8; bytes_len];
    getrandom_fill(&mut buf).map_err(|_| BrokerError::RngUnavailable)?;
    let encoded = hex::encode(&buf);
    buf.zeroize();
    Ok(format!("{prefix}{encoded}"))
}

pub(crate) fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    hex::encode(digest)
}

/// Opaque session identifier (`sess_<hex>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SessionId(String);

impl SessionId {
    pub(crate) fn generate() -> Result<Self, BrokerError> {
        Ok(Self(random_hex("sess_", 16)?))
    }

    /// Borrow as `&str`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Session bearer token presented by an untrusted agent/plugin client.
///
/// The broker stores only the SHA-256 digest of this token and verifies it in
/// constant time. Memory is zeroized on drop.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SessionToken(String);

impl SessionToken {
    pub(crate) fn generate() -> Result<Self, BrokerError> {
        Ok(Self(random_hex("zcs_", 32)?))
    }

    /// Wrap a token received over a transport boundary for broker verification.
    pub fn from_raw(raw: impl Into<String>) -> Result<Self, BrokerError> {
        let s = raw.into();
        if s.len() < 16 || s.len() > 256 || !s.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(BrokerError::Unauthorized);
        }
        Ok(Self(s))
    }

    /// Expose the raw token bytes for transport framing (caller must keep secret).
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    /// Compute the SHA-256 digest stored by the broker.
    pub(crate) fn digest(&self) -> String {
        sha256_hex(self.0.as_bytes())
    }
}

impl fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionToken(<redacted>)")
    }
}

/// Unforgeable host-only authority handle minted once alongside a [`crate::ChatBroker`].
///
/// Cannot be serialized, cloned into untrusted code, or reconstructed from JSON.
/// Required for session creation, activation, revocation, approval, rejection,
/// and commit. Bound to a single broker instance via a 256-bit secret.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct HostAuthority {
    secret: [u8; 32],
}

impl HostAuthority {
    pub(crate) fn generate() -> Result<(Self, [u8; 32]), BrokerError> {
        let mut secret = [0u8; 32];
        getrandom_fill(&mut secret).map_err(|_| BrokerError::RngUnavailable)?;
        let expected_hash = Sha256::digest(secret);
        let mut hash_arr = [0u8; 32];
        hash_arr.copy_from_slice(&expected_hash);
        Ok((Self { secret }, hash_arr))
    }

    pub(crate) fn verify(&self, expected_hash: &[u8; 32]) -> Result<(), BrokerError> {
        let actual_hash = Sha256::digest(self.secret);
        if constant_time_eq(actual_hash.as_slice(), expected_hash.as_slice()) {
            Ok(())
        } else {
            Err(BrokerError::InvalidAuthority)
        }
    }

    pub(crate) fn secret_hex_for_sanitizer(&self) -> String {
        hex::encode(self.secret)
    }
}

impl fmt::Debug for HostAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HostAuthority(<redacted>)")
    }
}
