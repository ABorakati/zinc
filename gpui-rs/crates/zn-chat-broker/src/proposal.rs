//! Immutable proposal records, canonical SHA-256 digests, and state machine.
//!
//! Once staged by an agent session, a proposal's target, kind, action payload,
//! base version, and digest can never be altered. Only the trusted host can
//! approve, reject, revoke, or perform a one-shot commit after rechecking
//! resource version and session status.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::BrokerError;
use crate::policy::ProposalKind;
use crate::scope::{ResourceTarget, ResourceVersion};
use crate::token::{SessionId, random_hex};

/// Opaque immutable proposal identifier (`prop_<hex>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProposalId(String);

impl ProposalId {
    pub(crate) fn generate() -> Result<Self, BrokerError> {
        Ok(Self(random_hex("prop_", 16)?))
    }

    /// Borrow as `&str`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProposalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// SHA-256 digest binding a proposal's identity, scope, payload, and base version.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProposalDigest(String);

impl ProposalDigest {
    /// Construct from a hex string received from the host review UI.
    pub fn new(hex_digest: impl Into<String>) -> Self {
        Self(hex_digest.into())
    }

    /// Borrow as `&str`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProposalDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Strongly typed immutable mutation proposed by an untrusted session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProposalAction {
    UpdateItem {
        fields: BTreeMap<String, String>,
    },
    AddTags {
        tags: Vec<String>,
    },
    RemoveTags {
        tags: Vec<String>,
    },
    CreateAnnotation {
        page: u32,
        annotation_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comment: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    AddNote {
        body: String,
    },
}

impl ProposalAction {
    /// Corresponding closed [`ProposalKind`].
    pub fn kind(&self) -> ProposalKind {
        match self {
            Self::UpdateItem { .. } => ProposalKind::UpdateItem,
            Self::AddTags { .. } => ProposalKind::AddTags,
            Self::RemoveTags { .. } => ProposalKind::RemoveTags,
            Self::CreateAnnotation { .. } => ProposalKind::CreateAnnotation,
            Self::AddNote { .. } => ProposalKind::AddNote,
        }
    }
}

/// Lifecycle state of an immutable proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ProposalStatus {
    /// Staged by the session; awaiting trusted host decision.
    Pending,
    /// Explicitly approved by the trusted host at `approved_version`.
    Approved {
        approved_at_ms: u64,
        approved_version: ResourceVersion,
    },
    /// Internal in-flight one-shot guard preventing concurrent double-commits.
    Committing,
    /// Permanently committed to the host (terminal).
    Committed {
        committed_at_ms: u64,
        resulting_version: ResourceVersion,
    },
    /// Rejected by the trusted host (terminal).
    Rejected {
        rejected_at_ms: u64,
        reason: String,
    },
    /// Revoked due to session or host revocation (terminal).
    Revoked {
        revoked_at_ms: u64,
        reason: String,
    },
    /// Invalidated because the underlying resource version changed (terminal).
    Stale {
        expected: ResourceVersion,
        actual: ResourceVersion,
    },
    /// Host failed to apply the proposal; never faked as committed (terminal).
    CommitFailed { reason: String },
}

impl ProposalStatus {
    /// Returns `true` when the proposal can be invalidated by session revocation.
    pub fn is_revocable(&self) -> bool {
        matches!(self, Self::Pending | Self::Approved { .. })
    }
}

/// Immutable core of a staged proposal. All fields are private so nothing can
/// mutate the reviewed content after creation.
#[derive(Debug, Clone)]
pub(crate) struct ImmutableProposal {
    id: ProposalId,
    session_id: SessionId,
    target: ResourceTarget,
    action: ProposalAction,
    base_version: ResourceVersion,
    rationale: Option<String>,
    created_at_ms: u64,
    digest: ProposalDigest,
    status: ProposalStatus,
}

/// Read-only snapshot returned to the trusted host for review and audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalSnapshot {
    pub id: ProposalId,
    pub session_id: SessionId,
    pub target: ResourceTarget,
    pub kind: ProposalKind,
    pub action: ProposalAction,
    pub base_version: ResourceVersion,
    pub rationale: Option<String>,
    pub created_at_ms: u64,
    pub digest: ProposalDigest,
    pub status: ProposalStatus,
}

impl ImmutableProposal {
    #[allow(
        clippy::too_many_arguments,
        reason = "constructs an immutable proposal binding all verified fields together"
    )]
    pub(crate) fn new(
        broker_id: &str,
        session_id: SessionId,
        target: ResourceTarget,
        action: ProposalAction,
        base_version: ResourceVersion,
        rationale: Option<String>,
        created_at_ms: u64,
    ) -> Result<Self, BrokerError> {
        let id = ProposalId::generate()?;
        let digest = compute_digest(
            broker_id,
            &id,
            &session_id,
            &target,
            &action,
            &base_version,
            rationale.as_deref(),
            created_at_ms,
        )?;
        Ok(Self {
            id,
            session_id,
            target,
            action,
            base_version,
            rationale,
            created_at_ms,
            digest,
            status: ProposalStatus::Pending,
        })
    }

    pub(crate) fn id(&self) -> &ProposalId {
        &self.id
    }

    pub(crate) fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    pub(crate) fn target(&self) -> &ResourceTarget {
        &self.target
    }

    pub(crate) fn action(&self) -> &ProposalAction {
        &self.action
    }

    pub(crate) fn base_version(&self) -> &ResourceVersion {
        &self.base_version
    }

    pub(crate) fn digest(&self) -> &ProposalDigest {
        &self.digest
    }

    pub(crate) fn status(&self) -> &ProposalStatus {
        &self.status
    }

    pub(crate) fn set_status(&mut self, status: ProposalStatus) {
        self.status = status;
    }

    pub(crate) fn snapshot(&self) -> ProposalSnapshot {
        ProposalSnapshot {
            id: self.id.clone(),
            session_id: self.session_id.clone(),
            target: self.target.clone(),
            kind: self.action.kind(),
            action: self.action.clone(),
            base_version: self.base_version.clone(),
            rationale: self.rationale.clone(),
            created_at_ms: self.created_at_ms,
            digest: self.digest.clone(),
            status: self.status.clone(),
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "digest covers every immutable proposal field explicitly"
)]
fn compute_digest(
    broker_id: &str,
    id: &ProposalId,
    session_id: &SessionId,
    target: &ResourceTarget,
    action: &ProposalAction,
    base_version: &ResourceVersion,
    rationale: Option<&str>,
    created_at_ms: u64,
) -> Result<ProposalDigest, BrokerError> {
    let canonical = serde_json::json!({
        "broker_id": broker_id,
        "id": id.as_str(),
        "session_id": session_id.as_str(),
        "target": target,
        "kind": action.kind(),
        "action": action,
        "base_version": base_version,
        "rationale": rationale,
        "created_at_ms": created_at_ms,
    });
    let bytes = serde_json::to_vec(&canonical)
        .map_err(|_| BrokerError::InvalidArgument("failed to encode proposal digest"))?;
    let mut hasher = Sha256::new();
    hasher.update(b"zn-chat-broker:proposal:v1:");
    hasher.update(&bytes);
    Ok(ProposalDigest(hex::encode(hasher.finalize())))
}
