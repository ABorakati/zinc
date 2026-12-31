//! The old local-API contract (`core/src/api.ts` and its feature modules, `connector-host`) on the
//! app's own server, so Word, Office.js, the browser connector and other tools can call every route
//! they called on the old Bun server.
//!
//! `connector_server.rs` only calls [`handle`] once per request (after the request guard, before its
//! own routes). Each route group lives in its own file and answers `None` for paths it does not own,
//! so the server's older routes keep answering those:
//!
//! - `integration.rs`: `/connector/document/*`, `/zotero-next/integration/*` (Word add-in protocol)
//! - `cite.rs`: `/api/cite/{format,styles*,locales/:lang,settings}`
//! - `files.rs`: `/api/files/*`, `/api/open-url`, `/api/attachments/:key/{reveal,open-external}`
//! - `changes.rs`: `/api/changes*`, `/api/batch`
//! - `sync.rs`: `/api/sync/*`, `/api/websync/*`
//! - `library.rs`: every other write/maintenance route (items, collections, searches, duplicates,
//!   maintenance, add, io, attachments, tag colours, references, full text)

use std::sync::Arc;

use serde_json::{json, Value};
use zn_base::error::CoreError;
use zn_base::http::{error_response, json_response};
use zn_base::traits::HttpBackend;
use zn_base::types::{ApiRequest, ApiResponse};
use zn_db::db::rusqlite_backend::RusqliteBackend;

use crate::connector_server::UiSelectionState;

mod changes;
mod cite;
mod files;
pub(crate) mod integration;
mod library;
mod sync;
pub(crate) mod zotero_local_api;
#[cfg(test)]
pub(crate) mod test_support;

/// Everything a route group needs from the server that called it. Built once per request.
pub(crate) struct RouteCtx<'a> {
    /// The library database of the server thread (one request at a time).
    pub db: &'a RusqliteBackend,
    /// File path of the library, `None` for an in-memory one.
    pub db_path: Option<&'a str>,
    /// Live selection / reveal state and the citation engine shared by both listeners.
    pub ui_selection: &'a Arc<UiSelectionState>,
    /// Outbound HTTP (a disabled backend when the process runs offline).
    pub http: &'a dyn HttpBackend,
}

/// Answers a request with one of the old routes, or `None` when the path is not one of them.
pub(crate) fn handle(ctx: &RouteCtx<'_>, req: &ApiRequest) -> Option<ApiResponse> {
    let path = req.path.as_str();
    if path.starts_with("/connector/document/") || path.starts_with("/zotero-next/integration/") {
        return integration::handle(ctx, req);
    }
    let tail = path.strip_prefix("/api/")?;
    if tail.starts_with("cite/") {
        // `/api/cite/document*` and `/api/cite/search` have their own handlers in the server.
        if tail.starts_with("cite/document") || tail == "cite/search" {
            return None;
        }
        return cite::handle(ctx, req);
    }
    if tail.starts_with("files/") || tail == "open-url" || is_attachment_os_route(tail) {
        return files::handle(ctx, req);
    }
    if tail == "changes" || tail.starts_with("changes/") || tail == "batch" {
        return changes::handle(ctx, req);
    }
    if tail.starts_with("sync/") || tail.starts_with("websync/") {
        return sync::handle(ctx, req);
    }
    if tail.is_empty()
        || tail.starts_with("users/")
        || tail == "groups"
        || tail.starts_with("groups/")
    {
        return zotero_local_api::handle(ctx, req, ctx.ui_selection.zotero_local_api_enabled());
    }
    library::handle(ctx, req)
}

fn is_attachment_os_route(tail: &str) -> bool {
    let mut parts = tail.split('/');
    parts.next() == Some("attachments")
        && parts.next().is_some()
        && matches!(parts.next(), Some("reveal" | "open-external"))
        && parts.next().is_none()
}

/// `{ "error": message }` with a status, the old servers' error shape.
pub(crate) fn error_json(status: u16, message: &str) -> ApiResponse {
    json_response(status, &json!({ "error": message }))
}

/// A core error as the old server answered it (`{error}` plus the cause's status).
pub(crate) fn core_error(err: &CoreError) -> ApiResponse {
    error_response(err)
}

/// The request body as a JSON value; `None` when it is empty or not JSON.
pub(crate) fn body_json(req: &ApiRequest) -> Option<Value> {
    serde_json::from_slice(req.body.as_deref()?).ok()
}
