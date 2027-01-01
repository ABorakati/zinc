//! Validated identity, version, and source-scope types.
//!
//! Every session carries an immutable [`SessionScope`] binding it to exactly
//! one library, explicit item/attachment allowlists, optional parent-child
//! attachment constraints, and closed allowlists of read tools and proposal kinds.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::BrokerError;
use crate::policy::{ProposalKind, ReadTool};

/// Maximum length accepted for an item or attachment key.
pub const MAX_KEY_LEN: usize = 64;

/// Non-zero library identifier matching Zinc's library ids (`1` = My Library).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct LibraryId(u64);

impl LibraryId {
    /// Construct a validated non-zero library identifier.
    pub fn new(id: u64) -> Result<Self, BrokerError> {
        if id == 0 {
            return Err(BrokerError::InvalidArgument("library id must be >= 1"));
        }
        Ok(Self(id))
    }

    /// Return the raw numeric identifier.
    pub fn get(self) -> u64 {
        self.0
    }
}

impl TryFrom<u64> for LibraryId {
    type Error = BrokerError;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<LibraryId> for u64 {
    fn from(id: LibraryId) -> Self {
        id.0
    }
}

impl fmt::Display for LibraryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

fn validate_key(raw: &str) -> Result<String, BrokerError> {
    if raw.is_empty() || raw.len() > MAX_KEY_LEN {
        return Err(BrokerError::InvalidArgument("invalid resource key length"));
    }
    if raw == "." || raw == ".." || raw.contains("..") {
        return Err(BrokerError::InvalidArgument("invalid resource key"));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(BrokerError::InvalidArgument(
            "resource key contains disallowed characters",
        ));
    }
    Ok(raw.to_owned())
}

/// Validated opaque item key (ASCII alphanumeric, `-`, `_`, max 64 chars).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ItemKey(String);

impl ItemKey {
    /// Validate and construct an [`ItemKey`].
    pub fn new(raw: impl AsRef<str>) -> Result<Self, BrokerError> {
        Ok(Self(validate_key(raw.as_ref())?))
    }

    /// Borrow the key as `&str`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ItemKey {
    type Error = BrokerError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<ItemKey> for String {
    fn from(k: ItemKey) -> Self {
        k.0
    }
}

impl fmt::Display for ItemKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Validated opaque attachment key (ASCII alphanumeric, `-`, `_`, max 64 chars).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AttachmentKey(String);

impl AttachmentKey {
    /// Validate and construct an [`AttachmentKey`].
    pub fn new(raw: impl AsRef<str>) -> Result<Self, BrokerError> {
        Ok(Self(validate_key(raw.as_ref())?))
    }

    /// Borrow the key as `&str`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for AttachmentKey {
    type Error = BrokerError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<AttachmentKey> for String {
    fn from(k: AttachmentKey) -> Self {
        k.0
    }
}

impl fmt::Display for AttachmentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Monotonic version plus optional content hash for stale-write detection.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceVersion {
    /// Monotonic revision number reported by the host.
    pub revision: u64,
    /// Optional SHA-256 or opaque content digest (e.g. for PDF bytes or text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
}

impl ResourceVersion {
    /// Construct a version with only a numeric revision.
    pub fn new(revision: u64) -> Self {
        Self {
            revision,
            content_hash: None,
        }
    }

    /// Construct a version with both numeric revision and content hash.
    pub fn with_hash(revision: u64, content_hash: impl Into<String>) -> Self {
        Self {
            revision,
            content_hash: Some(content_hash.into()),
        }
    }
}

/// Target resource referenced by a read or proposal.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceTarget {
    /// Top-level library item.
    Item {
        library_id: LibraryId,
        item_key: ItemKey,
    },
    /// Attachment belonging to a library (and optionally verified parent item).
    Attachment {
        library_id: LibraryId,
        attachment_key: AttachmentKey,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_item_key: Option<ItemKey>,
    },
}

impl ResourceTarget {
    /// Return the target library id.
    pub fn library_id(&self) -> LibraryId {
        match self {
            Self::Item { library_id, .. } | Self::Attachment { library_id, .. } => *library_id,
        }
    }

    /// Return the primary key string (`item_key` or `attachment_key`).
    pub fn primary_key(&self) -> &str {
        match self {
            Self::Item { item_key, .. } => item_key.as_str(),
            Self::Attachment { attachment_key, .. } => attachment_key.as_str(),
        }
    }
}

/// How much of the library a session reaches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LibraryAccess {
    /// Only the papers, notes and files listed in the scope.
    #[default]
    Listed,
    /// Everything, with Zinc's tools that do not change it.
    ReadAll,
    /// Everything, with all of Zinc's tools. The user answers each change.
    AskBeforeChanges,
}

/// Immutable source-scoped capability grant for a single chat session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionScope {
    /// Single library this session is bound to.
    pub library_id: LibraryId,
    /// Explicitly allowed item keys in `library_id`.
    pub allowed_items: BTreeSet<ItemKey>,
    /// Explicitly allowed read-only note keys in `library_id`.
    ///
    /// Notes placed here are readable via `get_item` / `get_fulltext` (and may
    /// appear in child note lists / search hits) but are never valid targets
    /// for `propose_*` tools or PDF tools.
    #[serde(default)]
    pub allowed_notes: BTreeSet<ItemKey>,
    /// Explicitly allowed attachment keys in `library_id`.
    pub allowed_attachments: BTreeSet<AttachmentKey>,
    /// Optional verified parent binding for each allowed attachment.
    ///
    /// When an attachment appears here, the host-resolved parent item key must
    /// match this binding so an attachment cannot be used to pivot to another item.
    #[serde(default)]
    pub attachment_parents: BTreeMap<AttachmentKey, ItemKey>,
    /// Explicitly enabled scoped read tools.
    pub allowed_read_tools: BTreeSet<ReadTool>,
    /// Explicitly enabled immutable proposal tools.
    pub allowed_proposal_kinds: BTreeSet<ProposalKind>,
    /// Whether `search_library` (strictly filtered to this scope) is allowed.
    /// Defaults to `false` (deny by default).
    #[serde(default)]
    pub allow_library_scoped_search: bool,
    /// Beyond [`LibraryAccess::Listed`] the lists above are not used.
    #[serde(default)]
    pub library_access: LibraryAccess,
}

impl SessionScope {
    /// The session is not limited to listed papers.
    pub fn is_whole_library(&self) -> bool {
        self.library_access != LibraryAccess::Listed
    }

    pub fn allows_item(&self, key: &ItemKey) -> bool {
        self.is_whole_library() || self.allowed_items.contains(key)
    }

    pub fn allows_note(&self, key: &ItemKey) -> bool {
        self.is_whole_library() || self.allowed_notes.contains(key)
    }

    /// Validate internal consistency of the scope before creating a session.
    pub fn validate(&self) -> Result<(), BrokerError> {
        if !self.is_whole_library()
            && self.allowed_items.is_empty()
            && self.allowed_notes.is_empty()
            && self.allowed_attachments.is_empty()
        {
            return Err(BrokerError::InvalidConfig(
                "scope must allow at least one item, note, or attachment",
            ));
        }
        for (att, parent) in &self.attachment_parents {
            if !self.allowed_attachments.contains(att) {
                return Err(BrokerError::InvalidConfig(
                    "attachment_parents references an attachment outside allowed_attachments",
                ));
            }
            if !self.allowed_items.is_empty() && !self.allowed_items.contains(parent) {
                // Only reject if the caller bound attachment_parents to an item explicitly
                // outside allowed_items while allowed_items is non-empty — actually even
                // with empty allowed_items, an attachment-only scope is valid if parent is
                // recorded only for binding verification!
                return Err(BrokerError::InvalidConfig(
                    "attachment_parents references a parent outside allowed_items",
                ));
            }
        }
        if self.allowed_read_tools.contains(&ReadTool::SearchLibrary)
            && !self.allow_library_scoped_search
        {
            return Err(BrokerError::InvalidConfig(
                "search_library requires allow_library_scoped_search = true",
            ));
        }
        Ok(())
    }

    /// Ensure `library_id` matches this session's bound library.
    pub fn check_library(&self, library_id: LibraryId) -> Result<(), BrokerError> {
        if self.library_id != library_id {
            return Err(BrokerError::ScopeDenied);
        }
        Ok(())
    }

    /// Ensure `(library_id, item_key)` is explicitly allowed for write proposals / full item access.
    pub fn check_item(&self, library_id: LibraryId, item_key: &ItemKey) -> Result<(), BrokerError> {
        self.check_library(library_id)?;
        if !self.allows_item(item_key) {
            return Err(BrokerError::ScopeDenied);
        }
        Ok(())
    }

    /// Ensure `(library_id, key)` is explicitly allowed as either an item or a read-only note.
    pub fn check_item_or_note(
        &self,
        library_id: LibraryId,
        key: &ItemKey,
    ) -> Result<(), BrokerError> {
        self.check_library(library_id)?;
        if !self.allows_item(key) && !self.allows_note(key) {
            return Err(BrokerError::ScopeDenied);
        }
        Ok(())
    }

    /// The files of a paper that the session may read.
    pub(crate) fn files_of(&self, item: &ItemKey) -> Vec<AttachmentKey> {
        self.attachment_parents
            .iter()
            .filter(|(_, parent)| *parent == item)
            .map(|(file, _)| file.clone())
            .collect()
    }

    /// Ensure `(library_id, attachment_key, resolved_parent)` is explicitly allowed.
    pub fn check_attachment(
        &self,
        library_id: LibraryId,
        attachment_key: &AttachmentKey,
        resolved_parent: Option<&ItemKey>,
    ) -> Result<(), BrokerError> {
        self.check_library(library_id)?;
        if !self.is_whole_library() && !self.allowed_attachments.contains(attachment_key) {
            return Err(BrokerError::ScopeDenied);
        }
        if let Some(expected_parent) = self.attachment_parents.get(attachment_key)
            && resolved_parent != Some(expected_parent)
        {
            return Err(BrokerError::ScopeDenied);
        }
        Ok(())
    }

    /// Ensure a resolved [`ResourceTarget`] is inside this session's scope.
    pub fn check_target(&self, target: &ResourceTarget) -> Result<(), BrokerError> {
        match target {
            ResourceTarget::Item {
                library_id,
                item_key,
            } => self.check_item(*library_id, item_key),
            ResourceTarget::Attachment {
                library_id,
                attachment_key,
                parent_item_key,
            } => self.check_attachment(*library_id, attachment_key, parent_item_key.as_ref()),
        }
    }

    /// Check whether a raw key string belongs to allowed items, allowed notes, or allowed attachments.
    pub fn contains_any_key(&self, raw_key: &str) -> bool {
        self.is_whole_library()
            || self.allowed_items.iter().any(|k| k.as_str() == raw_key)
            || self.allowed_notes.iter().any(|k| k.as_str() == raw_key)
            || self
                .allowed_attachments
                .iter()
                .any(|k| k.as_str() == raw_key)
    }

    /// Check whether a read tool is enabled for this session.
    pub fn is_read_tool_allowed(&self, tool: ReadTool) -> bool {
        if tool == ReadTool::SearchLibrary && !self.allow_library_scoped_search {
            return false;
        }
        self.allowed_read_tools.contains(&tool)
    }

    /// Check whether a proposal kind is enabled for this session.
    pub fn is_proposal_kind_allowed(&self, kind: ProposalKind) -> bool {
        self.allowed_proposal_kinds.contains(&kind)
    }
}
