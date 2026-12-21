#![forbid(unsafe_code)]

//! Pure-Rust plugin host permission evaluator and NDJSON JSON-RPC batch framer
//! for Zinc (`zn-plugin-sup`).
//!
//! This crate is 100% pure Rust with no OS or async runtime dependencies and
//! compiles cleanly to `wasm32-unknown-unknown`.

pub mod blocklist;
pub mod permissions;
pub mod rpc;

pub use blocklist::{BlockSeverity, PluginBlocklist, PluginBlocklistEntry};

pub use permissions::{
    capability_tier, check_net_host_allowed, declared_permissions, describe_permissions,
    diff_install_permissions, diff_install_permissions_with_seen, diff_plugin_permissions_json,
    entry_is_private, evaluate_permission_check, host_pattern_matches, is_ip_literal,
    is_known_capability, is_private_host, known_capabilities, list_permissions, match_net_host,
    net_host_tier, normalize_host, optional_ids, parse_host_entry, permission_state,
    permission_tier, required_ids, semver_compare, ApprovalDiff, DeclaredPermissions,
    DiffPermissionsRequest, Grants, InstallAction, ManifestNetPermissions, ManifestPermissions,
    ManifestShellPermissions, NetHostMatch, ParsedHostEntry, PermissionState, PluginManifest,
    PromptGroup, PromptItem, RiskTier, Scheme, MANIFEST_SCHEMA_JSON, NET_PREFIX,
};
pub use rpc::{
    build_refusal_response, encode_rpc_error, encode_rpc_message, encode_rpc_ok,
    encode_rpc_response, extract_frame_head, max_frame_bytes, parse_ndjson_frames,
    parse_ndjson_frames_with_limit, BatchDispatchResult, BorrowedFrame, CorrelatedResponse,
    FramedLine, MalformedFrame, NdjsonFramer, OrphanResponse, ParsedChunk, PendingRequest,
    RpcBatchCorrelator, RpcBatchDispatcher, RpcNotification, RpcRequest, WireError, WireResult,
    DEFAULT_MAX_MEMORY_MB, FRAME_HEAD_BYTES,
};
