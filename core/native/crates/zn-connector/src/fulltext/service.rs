//! Find Full Text service (`core/src/fulltext/service.ts`) and PDF attachment saver
//! (`core/src/fulltext/save.ts`).
//!
//! Portable and `wasm32-unknown-unknown` clean over `SqlBackend`, `FsBackend`,
//! `HttpBackend`, and `Clock`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_db::db::keys::{derive_columns, generate_key};
use zn_db::db::libraries::assert_files_writable;
use zn_db::db::tags::add_tags;
use zn_base::error::{CoreError, CoreResult};
use zn_db::files::storage::{
    TargetRequest, copy_verified_with, own_storage_dir, read_config_from_fs, storage_target_for_with,
    storage_view, stored_form_for_new_link,
};
use crate::fulltext::host::{
    BodyKind, BodyStore, BuildOptions, Command, EngineInstitution, FulltextSettings, Handoff,
    ItemId, ItemSnapshot, OpErrKind, Outcome, PROTOCOL, PersistStore, ProgressRow, RunId,
    RunReport, Runner, RunnerCallbacks, SavePdfReq, build_engine_config, encode_uri_component,
    join_path, load_settings_with, normalize_institution, parse_federation_search,
    resolve_institution, save_settings_with, search_presets, session_hosts, snapshot_items_with,
    warmup_target,
};
use crate::fulltext::http::{HttpClient, OpError};
use crate::fulltext::login::{BrowserBridge, LoginEnv};
use crate::fulltext::wasm::WasmHost;
use zn_base::traits::{Clock, FsBackend, HttpBackend, HttpRequest, SqlBackend, SqlValue};
use zn_base::util::netguard::ParsedUrl;

// ============================================================================
// save.ts
// ============================================================================

const PDF_MAGIC: &[u8] = b"%PDF-";

fn title_for_version(version: &str) -> &'static str {
    match version {
        "accepted" => "Accepted Version",
        "submitted" => "Submitted Version",
        _ => "Full Text PDF",
    }
}

/// Refuse to store proxied / sign-in URLs: only the canonical article URL belongs on the attachment.
pub fn is_storable_url(url: &str, ezproxy_suffix: &str) -> bool {
    let Ok(u) = ParsedUrl::parse(url) else {
        return false;
    };
    if u.scheme != "http" && u.scheme != "https" {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    if lower.contains("login?qurl=")
        || lower.contains("/redirector/")
        || lower.contains("samlrequest")
    {
        return false;
    }
    let suffix = ezproxy_suffix
        .trim()
        .to_ascii_lowercase()
        .trim_start_matches('.')
        .to_owned();
    if !suffix.is_empty() {
        let host = u.hostname.to_ascii_lowercase();
        if host == suffix || host.ends_with(&format!(".{suffix}")) {
            return false;
        }
    }
    true
}

fn safe_filename(s: &str) -> String {
    let mut cleaned = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if matches!(
            ch,
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
        ) || (ch as u32) <= 0x1f
        {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_ws && !cleaned.is_empty() {
                cleaned.push(' ');
                prev_ws = true;
            }
        } else {
            cleaned.push(ch);
            prev_ws = false;
        }
    }
    let trimmed = cleaned.trim();
    let limited: String = trimmed.chars().take(100).collect();
    limited.trim().to_owned()
}

fn extract_four_digit_year(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    let mut i = 0usize;
    while i + 4 <= b.len() {
        if b[i..i + 4].iter().all(|c| c.is_ascii_digit()) {
            let left_ok = i == 0 || !b[i - 1].is_ascii_digit();
            let right_ok = i + 4 == b.len() || !b[i + 4].is_ascii_digit();
            if left_ok && right_ok {
                return std::str::from_utf8(&b[i..i + 4]).ok();
            }
        }
        i += 1;
    }
    None
}

/// `"Smith - 2020 - Title"` like Zotero's default attachment file name.
pub fn base_name_for(data: &Value) -> String {
    let who = data
        .get("creators")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
                .or_else(|| arr.first())
        })
        .and_then(|c| {
            c.get("lastName")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| c.get("name").and_then(Value::as_str))
        })
        .unwrap_or("")
        .trim();

    let year = data
        .get("date")
        .and_then(Value::as_str)
        .and_then(extract_four_digit_year)
        .unwrap_or("")
        .trim();

    let title = data
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    let parts: Vec<&str> = [who, year, title]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect();
    let name = safe_filename(&parts.join(" - "));
    if name.is_empty() {
        "document".to_owned()
    } else {
        name
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavePdfResult {
    pub attachment_key: String,
    pub filename: String,
}

pub struct SavePdfCtx<'a, 'b> {
    pub db: &'a dyn SqlBackend,
    pub fs: &'a dyn FsBackend,
    pub clock: &'a dyn Clock,
    pub db_file: Option<&'a str>,
    pub data_dir: &'a str,
    pub base_dir: Option<&'a str>,
    pub bodies: &'b mut BodyStore,
    pub key_of_item: &'b dyn Fn(ItemId) -> Option<String>,
    pub ezproxy_suffix: &'a str,
    pub after_save: Option<&'b mut dyn FnMut(&str)>,
}

fn with_tx<T, F: FnOnce() -> CoreResult<T>>(db: &dyn SqlBackend, f: F) -> CoreResult<T> {
    db.begin_transaction()?;
    match f() {
        Ok(v) => {
            db.commit()?;
            Ok(v)
        }
        Err(e) => {
            let _ = db.rollback();
            Err(e)
        }
    }
}

pub fn save_pdf(ctx: SavePdfCtx<'_, '_>, req: &SavePdfReq) -> Result<SavePdfResult, OpError> {
    if !is_storable_url(&req.url_to_store, ctx.ezproxy_suffix) {
        return Err(OpError::new(
            OpErrKind::Internal,
            "refusing to store a non-canonical URL",
        ));
    }
    let Some(info) = ctx.bodies.get(req.body.handle).cloned() else {
        return Err(OpError::new(
            OpErrKind::Internal,
            "the staged PDF is not a file-backed body",
        ));
    };
    let Some(info_path) = info.path.clone() else {
        return Err(OpError::new(
            OpErrKind::Internal,
            "the staged PDF is not a file-backed body",
        ));
    };
    if info.kind != BodyKind::Pdf {
        return Err(OpError::new(
            OpErrKind::Internal,
            "the staged PDF is not a file-backed body",
        ));
    }

    let Some(parent_key) = (ctx.key_of_item)(req.item) else {
        return Err(OpError::new(OpErrKind::ParentGone, "unknown item"));
    };

    let parent_rows = ctx
        .db
        .query_rows(
            "SELECT data, deleted, library_id FROM items WHERE key = ? AND parent_key IS NULL",
            &[SqlValue::Text(parent_key.clone())],
        )
        .map_err(|e| OpError::new(OpErrKind::Io, e.to_string()))?;
    let Some(parent_row) = parent_rows.first() else {
        return Err(OpError::new(
            OpErrKind::ParentGone,
            "the parent item no longer exists",
        ));
    };
    if parent_row.get_i64("deleted").unwrap_or(0) != 0 {
        return Err(OpError::new(
            OpErrKind::ParentGone,
            "the parent item no longer exists",
        ));
    }

    let library_id = parent_row.get_i64("library_id").unwrap_or(1);
    if let Err(e) = assert_files_writable(ctx.db, library_id) {
        return Err(OpError::new(OpErrKind::NotEditable, e.to_string()));
    }

    let existing_pdf = ctx
        .db
        .query_rows(
            "SELECT 1 FROM items i JOIN attachments a ON a.item_key = i.key
             WHERE i.parent_key = ? AND i.deleted = 0 AND a.content_type = 'application/pdf' AND a.link_mode <> 'linked_url'
             AND (a.path IS NOT NULL)",
            &[SqlValue::Text(parent_key.clone())],
        )
        .map_err(|e| OpError::new(OpErrKind::Io, e.to_string()))?;
    if !existing_pdf.is_empty() {
        return Err(OpError::new(
            OpErrKind::AlreadyHasPdf,
            "the item already has a PDF attachment",
        ));
    }

    let parent: Value = serde_json::from_str(parent_row.get_str("data").unwrap_or("{}"))
        .map_err(|e| OpError::new(OpErrKind::Io, e.to_string()))?;

    let handle = req.body.handle;
    let res = save_pdf_inner(&ctx, req, &info_path, &parent_key, &parent);
    ctx.bodies.release(ctx.fs, handle);
    match res {
        Ok(ok) => {
            if let Some(after) = ctx.after_save {
                after(&ok.attachment_key);
            }
            Ok(ok)
        }
        Err(e) => Err(e),
    }
}

fn save_pdf_inner(
    ctx: &SavePdfCtx<'_, '_>,
    req: &SavePdfReq,
    info_path: &str,
    parent_key: &str,
    parent: &Value,
) -> Result<SavePdfResult, OpError> {
    let io_err = |e: CoreError| OpError::new(OpErrKind::Io, e.to_string());

    if req.trim_prefix > 0 {
        let bytes = ctx.fs.read_bytes(info_path).map_err(io_err)?;
        let trim = req.trim_prefix;
        if bytes.get(trim..trim + PDF_MAGIC.len()) != Some(PDF_MAGIC) {
            return Err(OpError::new(
                OpErrKind::Internal,
                "trim_prefix does not point at %PDF-",
            ));
        }
        ctx.fs
            .write_bytes(info_path, &bytes[trim..])
            .map_err(io_err)?;
    }

    let mut key = generate_key();
    while !ctx
        .db
        .query_rows(
            "SELECT 1 FROM items WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )
        .map_err(io_err)?
        .is_empty()
    {
        key = generate_key();
    }

    let plain_name = format!("{}.pdf", base_name_for(parent));
    let files_cfg = read_config_from_fs(ctx.fs, ctx.db_file);
    let s_view = storage_view(&files_cfg, ctx.db_file, None);
    let own_dir = own_storage_dir(ctx.db_file);
    let target = storage_target_for_with(
        ctx.db,
        &s_view,
        own_dir.as_deref(),
        &TargetRequest {
            key: key.clone(),
            name: plain_name.clone(),
            parent_key: Some(parent_key.to_owned()),
            ..Default::default()
        },
        &|p| ctx.fs.exists(p),
    )
    .map_err(io_err)?;

    let managed = target.custom;
    let dir = if managed {
        target.dir.clone()
    } else {
        join_path(&join_path(ctx.data_dir, "storage"), &key)
    };
    let dest = if managed {
        target.path.clone()
    } else {
        join_path(&dir, &plain_name)
    };
    let filename = dest
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&plain_name)
        .to_owned();

    ctx.fs.create_dir_all(&dir).map_err(io_err)?;
    if managed {
        copy_verified_with(ctx.fs, info_path, &dest).map_err(io_err)?;
        let _ = ctx.fs.remove_file(info_path);
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        let moved = std::path::Path::new(info_path).exists() && std::fs::rename(info_path, &dest).is_ok();
        #[cfg(target_arch = "wasm32")]
        let moved = false;
        if !moved {
            let data = ctx.fs.read_bytes(info_path).map_err(io_err)?;
            ctx.fs.write_bytes(&dest, &data).map_err(io_err)?;
            let _ = ctx.fs.remove_file(info_path);
        }
    }

    if let Some(ref copy_to) = target.copy_to
        && ctx.fs.create_dir_all(&copy_to.dir).is_ok()
    {
        let _ = copy_verified_with(ctx.fs, &dest, &copy_to.path);
    }

    let linked = managed && target.mode == "linked_file";
    let now = ctx.clock.now_iso();
    let title = if managed {
        target
            .title
            .as_deref()
            .unwrap_or_else(|| title_for_version(&req.version))
    } else {
        title_for_version(&req.version)
    };

    let mut data_map = Map::new();
    data_map.insert("key".into(), Value::String(key.clone()));
    data_map.insert("itemType".into(), Value::String("attachment".into()));
    data_map.insert("parentItem".into(), Value::String(parent_key.to_owned()));
    data_map.insert(
        "linkMode".into(),
        Value::String(if linked {
            "linked_file".into()
        } else {
            "imported_url".into()
        }),
    );
    data_map.insert("title".into(), Value::String(title.to_owned()));
    data_map.insert("accessDate".into(), Value::String(now.clone()));
    data_map.insert("url".into(), Value::String(req.url_to_store.clone()));
    data_map.insert("contentType".into(), Value::String("application/pdf".into()));
    data_map.insert("charset".into(), Value::String(String::new()));
    data_map.insert("filename".into(), Value::String(filename.clone()));
    data_map.insert("tags".into(), Value::Array(Vec::new()));
    data_map.insert("relations".into(), Value::Object(Map::new()));
    data_map.insert("dateAdded".into(), Value::String(now.clone()));
    data_map.insert("dateModified".into(), Value::String(now.clone()));
    if linked {
        data_map.insert("path".into(), Value::String(dest.clone()));
    }

    let cols = derive_columns(&data_map);
    let data_json = Value::Object(data_map).to_string();
    let link_mode = if linked { "linked_file" } else { "imported_url" };
    let stored_path = if linked {
        stored_form_for_new_link(&files_cfg, ctx.base_dir, &dest)
    } else {
        dest.clone()
    };

    let db_res = with_tx(ctx.db, || {
        ctx.db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified)
             VALUES(?, 'attachment', ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(parent_key.to_owned()),
                SqlValue::Text(cols.title),
                SqlValue::Text(cols.creators_summary),
                cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                cols.publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                SqlValue::Text(data_json),
                SqlValue::Text(now.clone()),
                SqlValue::Text(now.clone()),
            ],
        )?;
        ctx.db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path, url) VALUES(?, ?, 'application/pdf', ?, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(link_mode.to_owned()),
                SqlValue::Text(stored_path),
                SqlValue::Text(req.url_to_store.clone()),
            ],
        )?;
        Ok(())
    });

    if let Err(e) = db_res {
        if managed {
            let _ = ctx.fs.remove_file(&dest);
        }
        return Err(io_err(e));
    }

    if managed
        && let Some(ref tag) = target.tag
    {
        let _ = add_tags(ctx.db, &key, std::slice::from_ref(tag));
    }

    Ok(SavePdfResult {
        attachment_key: key,
        filename,
    })
}

// ============================================================================
// service.ts — API contract types & status mappings
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FullTextItemState {
    Queued,
    Searching,
    Downloading,
    Attached,
    AlreadyHasPdf,
    NeedsSignIn,
    NotFound,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullTextJobItem {
    pub key: String,
    pub title: String,
    pub state: FullTextItemState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FullTextJob {
    pub id: String,
    pub done: bool,
    pub items: Vec<FullTextJobItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullTextInstitution {
    pub id: String,
    pub name: String,
    pub realm: String,
    pub openathens_domain: String,
    pub shibboleth_entity_id: String,
    pub proxy_prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullTextSettingsView {
    pub institution: FullTextInstitution,
    pub methods: Vec<String>,
    pub institutional: bool,
    pub unpaywall_email: String,
    pub concurrency: i64,
    pub embedded_browser: bool,
    pub is_default_institution: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullTextInstitutionHit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openathens_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shibboleth_entity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_prefix: Option<String>,
    pub methods: Vec<String>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullTextSignInResult {
    pub result: String,
    pub institution: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullTextSignInStatus {
    pub available: bool,
    pub signed_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub institution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<Vec<String>>,
}

const PREFIX: &str = "zotero-fulltext-status-";

fn source_display_name(source: &str) -> &str {
    match source {
        "openalex" => "OpenAlex",
        "europepmc" => "Europe PMC",
        "biorxiv" => "bioRxiv / medRxiv",
        "pmc_s3" => "PubMed Central",
        "arxiv" => "arXiv",
        "unpaywall" => "Unpaywall",
        "zotero_oa" => "Zotero OA",
        "semantic_scholar" => "Semantic Scholar",
        "core" => "CORE",
        "alma" => "Library catalogue",
        "item_url" => "Item URL",
        "doi" => "DOI",
        "translator" | "extractor" => "Publisher page",
        "redirector" => "OpenAthens",
        "ezproxy" => "EZproxy",
        _ => source,
    }
}

pub fn source_label(route: Option<&str>, source: &str) -> String {
    let base = source_display_name(source);
    if route == Some("inst") {
        format!("Institutional access ({base})")
    } else {
        base.to_owned()
    }
}

fn status_text(id: &str) -> &str {
    match id {
        "queued" => "Waiting",
        "waiting-confirm" => "Waiting",
        "checking" => "Checking the item",
        "searching-oa" => "Searching open access sources",
        "downloading" => "Downloading",
        "waiting-host" => "Waiting for a publisher rate limit",
        "waiting-login" => "Waiting for sign-in",
        "signing-in" => "Signing in",
        "institutional" => "Trying institutional access",
        "challenge" => "The site shows a bot check",
        "saving" => "Saving the PDF",
        "network-down" => "Network is down",
        "saved-oa" => "Open access PDF attached",
        "saved-inst" => "PDF attached through institutional access",
        "skipped-has-pdf" => "Already has a PDF",
        "skipped-not-downloaded" => "The existing PDF is not downloaded",
        "not-editable" => "The library is read only",
        "skipped-not-regular" => "Not a regular item",
        "skipped-in-progress" => "Already being fetched",
        "no-identifier" => "No DOI or other identifier",
        "not-found" => "No full text found",
        "not-found-oa-only" => "No open access full text found",
        "not-entitled" => "Not available through your institution",
        "needs-login" => "Sign-in needed",
        "login-declined" => "Sign-in declined",
        "login-timeout" => "Sign-in timed out",
        "login-refused" => "Sign-in was refused",
        "login-ineffective" => "Sign-in did not give access",
        "misconfigured" => "Institutional access is not set up",
        "needs-user" => "Needs you: open the link in your browser",
        "no-pdf-link" => "No PDF link found on the page",
        "group-library" => "Group library skipped",
        "engine-restarted" => "The finder restarted; try again",
        "blocked" => "The publisher blocked automatic access",
        "cap-reached" => "Download limit reached; try later",
        "halted" => "Institutional access is paused",
        "cancelled" => "Cancelled",
        "timed-out" => "Timed out",
        "failed" => "Failed",
        _ => id,
    }
}

pub fn handoff_url(h: Option<&Handoff>) -> Option<String> {
    let h = h?;
    h.redirector_url
        .as_ref()
        .or(h.libkey_url.as_ref())
        .or(h.ezproxy_url.as_ref())
        .or(h.doi_url.as_ref())
        .cloned()
}

pub fn row_state(id: &str, state: &str) -> FullTextItemState {
    if id.starts_with("saved") {
        return FullTextItemState::Attached;
    }
    if id == "skipped-has-pdf" || id == "skipped-not-downloaded" {
        return FullTextItemState::AlreadyHasPdf;
    }
    if id == "no-identifier" || id.starts_with("not-found") || id == "not-entitled" {
        return FullTextItemState::NotFound;
    }
    if id == "needs-login"
        || id == "needs-user"
        || id == "blocked"
        || id.starts_with("login-")
        || id == "challenge"
    {
        return FullTextItemState::NeedsSignIn;
    }
    if state == "cancelled" || id == "cancelled" {
        return FullTextItemState::Cancelled;
    }
    if state == "failed" || state == "skipped" {
        return FullTextItemState::Failed;
    }
    if id == "downloading" || id == "saving" {
        return FullTextItemState::Downloading;
    }
    if state == "queued" || id == "queued" || id == "waiting-confirm" {
        return FullTextItemState::Queued;
    }
    FullTextItemState::Searching
}

pub fn final_item(cur: &FullTextJobItem, o: &Outcome) -> FullTextJobItem {
    let mut base = FullTextJobItem {
        key: cur.key.clone(),
        title: cur.title.clone(),
        state: FullTextItemState::Failed,
        source: None,
        message: None,
        attachment_key: None,
        handoff_url: None,
    };
    match o {
        Outcome::Saved {
            route,
            source,
            attachment_key,
            ..
        } => {
            let label = source_label(Some(route.as_str()), source);
            base.state = FullTextItemState::Attached;
            base.source = Some(label.clone());
            base.message = Some(format!("PDF attached from {label}"));
            base.attachment_key = attachment_key.rsplit('/').next().map(str::to_owned);
            base
        }
        Outcome::Skipped { reason } => {
            let (st, msg) = match reason.as_str() {
                "has_pdf" => (FullTextItemState::AlreadyHasPdf, "Already has a PDF".to_owned()),
                "pdf_added_meanwhile" => (
                    FullTextItemState::AlreadyHasPdf,
                    "A PDF was added meanwhile".to_owned(),
                ),
                "pdf_not_downloaded" => (
                    FullTextItemState::AlreadyHasPdf,
                    "A PDF record exists but its file is missing".to_owned(),
                ),
                "read_only" => (FullTextItemState::Failed, "The library is read only".to_owned()),
                "not_regular" => (FullTextItemState::Failed, "Not a regular item".to_owned()),
                "feed" => (FullTextItemState::Failed, "Feed items are skipped".to_owned()),
                "in_progress_elsewhere" => {
                    (FullTextItemState::Failed, "Already being fetched".to_owned())
                }
                other => (FullTextItemState::Failed, format!("Skipped: {other}")),
            };
            base.state = st;
            base.message = Some(msg);
            base
        }
        Outcome::NoIdentifier => {
            base.state = FullTextItemState::NotFound;
            base.message = Some("No DOI or other identifier to search with".to_owned());
            base
        }
        Outcome::NotFound { reason } => {
            base.state = FullTextItemState::NotFound;
            base.message = Some(if reason == "oa_only" {
                "No open access full text found".to_owned()
            } else {
                "No full text found".to_owned()
            });
            base
        }
        Outcome::NotEntitled { handoff } => {
            if let Some(url) = handoff_url(Some(handoff)) {
                base.state = FullTextItemState::NeedsSignIn;
                base.source = Some("Institutional access".to_owned());
                base.message = Some(
                    "No open access copy. Open the link in your browser and sign in with your institution".to_owned(),
                );
                base.handoff_url = Some(url);
            } else {
                base.state = FullTextItemState::NotFound;
                base.message = Some("Not available through your institution".to_owned());
            }
            base
        }
        Outcome::NeedsUser { why, handoff } => {
            if why == "network_down" || why == "engine_restarted" {
                base.state = FullTextItemState::Failed;
                base.message = Some(if why == "network_down" {
                    "Network is down".to_owned()
                } else {
                    "The finder restarted; try again".to_owned()
                });
                return base;
            }
            let msg = match why.as_str() {
                "login_declined" | "login_timeout" => {
                    "Sign-in needed: open the link and sign in with your institution".to_owned()
                }
                "login_refused" => "Sign-in was refused".to_owned(),
                "login_ineffective" => "Sign-in did not give access".to_owned(),
                "misconfigured" => "Institutional access is not set up".to_owned(),
                "challenge" => {
                    "The publisher shows a bot check: open the link in your browser".to_owned()
                }
                "no_pdf_link" => {
                    "No PDF link found: open the page in your browser".to_owned()
                }
                "handoff_requested" => "Open the link in your browser to get the PDF".to_owned(),
                "group_library" => "Group library skipped".to_owned(),
                other => format!("Needs you ({other})"),
            };
            base.state = FullTextItemState::NeedsSignIn;
            base.source = Some("Institutional access".to_owned());
            base.message = Some(msg);
            base.handoff_url = handoff_url(Some(handoff));
            base
        }
        Outcome::Blocked { host, handoff } => {
            base.state = FullTextItemState::NeedsSignIn;
            base.message = Some(format!(
                "{host} blocked automatic access: open the link in your browser"
            ));
            base.handoff_url = handoff_url(Some(handoff));
            base
        }
        Outcome::Deferred { cap } => {
            base.state = FullTextItemState::Failed;
            base.message = Some(format!("Download limit reached ({cap}); try again later"));
            base
        }
        Outcome::Halted { handoff } => {
            base.state = FullTextItemState::Failed;
            base.message = Some("Institutional access is paused".to_owned());
            base.handoff_url = handoff_url(Some(handoff));
            base
        }
        Outcome::Cancelled { .. } => {
            base.state = FullTextItemState::Cancelled;
            base.message = Some("Cancelled".to_owned());
            base
        }
        Outcome::Failed { code } => {
            base.state = FullTextItemState::Failed;
            base.message = Some(format!("Failed ({code})"));
            base
        }
    }
}

// ============================================================================
// FulltextService
// ============================================================================

struct JobRec {
    id: String,
    run: Option<RunId>,
    items: Vec<FullTextJobItem>,
    by_item_id: HashMap<ItemId, usize>,
    done: bool,
    cancelled: bool,
}

impl JobRec {
    fn snapshot(&self) -> FullTextJob {
        FullTextJob {
            id: self.id.clone(),
            done: self.done,
            items: self.items.clone(),
        }
    }
}

pub struct FulltextService {
    pub data_dir: String,
    pub db_file: Option<String>,
    pub base_dir: Option<String>,
    settings_override: Option<FulltextSettings>,
    jobs: HashMap<String, JobRec>,
    job_order: VecDeque<String>,
    run_to_job: HashMap<RunId, String>,
    pub runner: Runner,
    pub bodies: BodyStore,
    pub state: PersistStore,
    pub http_client: HttpClient,
    wasm: Option<WasmHost>,
    config_hash: String,
    next_run: RunId,
    next_item: ItemId,
    next_job_seq: u64,
    key_of: HashMap<RunId, HashMap<ItemId, String>>,
    ezproxy_suffix: String,
    seed: u64,
}

impl FulltextService {
    pub fn new(
        fs: &dyn FsBackend,
        data_dir: impl Into<String>,
        db_file: Option<String>,
        base_dir: Option<String>,
        settings_override: Option<FulltextSettings>,
        wasm: Option<WasmHost>,
    ) -> Self {
        let data_dir = data_dir.into();
        let _ = fs.create_dir_all(&data_dir);
        let tmp_dir = join_path(&join_path(&data_dir, "storage"), ".fulltext-tmp");
        let bodies = BodyStore::new(tmp_dir);
        bodies.sweep(fs);
        let state = PersistStore::load(fs, Some(join_path(&data_dir, "fulltext-state.json")));
        Self {
            data_dir,
            db_file,
            base_dir,
            settings_override,
            jobs: HashMap::new(),
            job_order: VecDeque::new(),
            run_to_job: HashMap::new(),
            runner: Runner::new(),
            bodies,
            state,
            http_client: HttpClient::new(),
            wasm,
            config_hash: String::new(),
            next_run: 1,
            next_item: 1,
            next_job_seq: 1,
            key_of: HashMap::new(),
            ezproxy_suffix: String::new(),
            seed: 0x9e37_79b9_7f4a_7c15,
        }
    }

    pub fn set_wasm(&mut self, wasm: WasmHost) {
        self.wasm = Some(wasm);
    }

    fn settings(&self, fs: &dyn FsBackend) -> FulltextSettings {
        self.settings_override
            .clone()
            .unwrap_or_else(|| load_settings_with(fs, &self.data_dir))
    }

    fn next_seed(&mut self) -> u64 {
        let mut z = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        self.seed = z;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) & ((1u64 << 53) - 1)
    }

    fn configure(&mut self, fs: &dyn FsBackend, embedded_browser: bool) {
        let s = self.settings(fs);
        let cfg = build_engine_config(&s, BuildOptions { embedded_browser });
        let hash = serde_json::to_string(&cfg).unwrap_or_default();
        self.ezproxy_suffix = cfg
            .institution
            .get("ezproxy")
            .and_then(|v| v.get("suffix"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if hash == self.config_hash && !self.runner.needs_configure {
            return;
        }
        let seed = self.next_seed();
        self.runner.send(vec![Command::Configure {
            protocol: PROTOCOL,
            config: cfg,
            persisted: self.state.get(),
            seed,
        }]);
        self.config_hash = hash;
    }

    fn new_job_id(&mut self, clock: &dyn Clock) -> String {
        let seq = self.next_job_seq;
        self.next_job_seq += 1;
        let ms = clock.now_ms() as u64;
        format!("ft-{ms:012x}-{seq:04x}")
    }

    /// Start a Find Full Text job and queue `start_run` on the runner.
    pub fn start(
        &mut self,
        db: &dyn SqlBackend,
        fs: &dyn FsBackend,
        clock: &dyn Clock,
        bridge: Option<&dyn BrowserBridge>,
        keys: &[String],
        open_access_only: bool,
    ) -> CoreResult<String> {
        if self.wasm.is_none() {
            return Err(CoreError::http(500, "Find Full Text engine is not loaded"));
        }
        if self.runner.active_runs() == 0 || self.runner.needs_configure {
            self.configure(fs, bridge.is_some());
        }
        if !open_access_only
            && !self.runner.login.signed_in(clock.now_ms())
            && self.session_cookies_present(fs, clock, bridge)
        {
            self.runner.login.mark_signed_in(clock.now_ms());
        }

        let snap = snapshot_items_with(db, fs, self.base_dir.as_deref(), keys, self.next_item)?;
        self.next_item += snap.items.len() as u64;

        let job_id = self.new_job_id(clock);
        let mut job_items = Vec::new();
        let mut by_item_id = HashMap::new();
        for m in snap.missing {
            job_items.push(FullTextJobItem {
                key: m,
                title: String::new(),
                state: FullTextItemState::Failed,
                source: None,
                message: Some("Item not found".to_owned()),
                attachment_key: None,
                handoff_url: None,
            });
        }
        for it in &snap.items {
            by_item_id.insert(it.snapshot.item, job_items.len());
            job_items.push(FullTextJobItem {
                key: it.key.clone(),
                title: it.title.clone(),
                state: FullTextItemState::Queued,
                source: None,
                message: None,
                attachment_key: None,
                handoff_url: None,
            });
        }

        let no_items = snap.items.is_empty();
        let mut rec = JobRec {
            id: job_id.clone(),
            run: None,
            items: job_items,
            by_item_id,
            done: no_items,
            cancelled: false,
        };

        if !no_items {
            let run = self.next_run;
            self.next_run += 1;
            rec.run = Some(run);
            self.run_to_job.insert(run, job_id.clone());
            let mut key_map = HashMap::new();
            let mut snapshots: Vec<ItemSnapshot> = Vec::with_capacity(snap.items.len());
            for it in snap.items {
                key_map.insert(it.snapshot.item, it.key);
                snapshots.push(it.snapshot);
            }
            self.key_of.insert(run, key_map);
            self.runner.send(vec![Command::StartRun {
                run,
                mode: if open_access_only {
                    "oa_only".to_owned()
                } else {
                    "full".to_owned()
                },
                interactive: false,
                items: snapshots,
                resume: Vec::new(),
            }]);
        }

        self.jobs.insert(job_id.clone(), rec);
        self.job_order.push_back(job_id.clone());
        while self.jobs.len() > 50 {
            let Some(oldest) = self.job_order.front().cloned() else {
                break;
            };
            if self.jobs.get(&oldest).is_some_and(|j| j.done) {
                self.job_order.pop_front();
                self.jobs.remove(&oldest);
            } else {
                break;
            }
        }

        Ok(job_id)
    }

    /// Drive the runner synchronously until quiet (or `max_iterations` reached).
    #[allow(clippy::too_many_arguments)]
    pub fn drive<'b>(
        &mut self,
        db: &dyn SqlBackend,
        fs: &dyn FsBackend,
        http_backend: &dyn HttpBackend,
        clock: &dyn Clock,
        bridge: Option<&dyn BrowserBridge>,
        mut after_save: Option<&'b mut dyn FnMut(&str)>,
        open_external: Option<&dyn Fn(&str)>,
        max_iterations: usize,
    ) {
        let Some(mut wasm) = self.wasm.take() else {
            return;
        };
        let inst_name = resolve_institution(self.settings(fs).institution.as_ref()).name;

        struct BridgeCb<'a, 'b> {
            db: &'a dyn SqlBackend,
            fs: &'a dyn FsBackend,
            clock: &'a dyn Clock,
            db_file: Option<&'a str>,
            data_dir: &'a str,
            base_dir: Option<&'a str>,
            ezproxy_suffix: &'a str,
            key_of: &'a mut HashMap<RunId, HashMap<ItemId, String>>,
            jobs: &'a mut HashMap<String, JobRec>,
            run_to_job: &'a mut HashMap<RunId, String>,
            after_save: Option<&'b mut dyn FnMut(&str)>,
        }

        impl<'a, 'b> RunnerCallbacks for BridgeCb<'a, 'b> {
            fn on_progress(&mut self, run: RunId, item: ItemId, row: ProgressRow) {
                let Some(job_id) = self.run_to_job.get(&run) else {
                    return;
                };
                let Some(job) = self.jobs.get_mut(job_id) else {
                    return;
                };
                let Some(&idx) = job.by_item_id.get(&item) else {
                    return;
                };
                let cur = &job.items[idx];
                if matches!(
                    cur.state,
                    FullTextItemState::Attached | FullTextItemState::Cancelled
                ) {
                    return;
                }
                let id = row.l10n.strip_prefix(PREFIX).unwrap_or(&row.l10n);
                let text = status_text(id);
                let message = match row
                    .args
                    .as_ref()
                    .and_then(|a| a.get("host"))
                    .filter(|h| !h.is_empty())
                {
                    Some(host) => format!("{text} ({host})"),
                    None => text.to_owned(),
                };
                let st = row_state(id, &row.state);
                let source = if matches!(
                    st,
                    FullTextItemState::Searching | FullTextItemState::Downloading
                ) {
                    row.route.as_deref().map(|r| {
                        if r == "inst" {
                            "Institutional access".to_owned()
                        } else {
                            "Open access".to_owned()
                        }
                    })
                } else {
                    cur.source.clone()
                };
                let handoff_url = row
                    .actions
                    .as_ref()
                    .and_then(|acts| {
                        acts.iter()
                            .find(|a| a.kind == "open_browser" && a.url.as_deref().is_some_and(|u| !u.is_empty()))
                            .and_then(|a| a.url.clone())
                    })
                    .or_else(|| cur.handoff_url.clone());

                job.items[idx] = FullTextJobItem {
                    key: cur.key.clone(),
                    title: cur.title.clone(),
                    state: st,
                    source,
                    message: Some(message),
                    attachment_key: cur.attachment_key.clone(),
                    handoff_url,
                };
            }

            fn on_run_finished(&mut self, report: RunReport) {
                let Some(job_id) = self.run_to_job.remove(&report.run) else {
                    return;
                };
                self.key_of.remove(&report.run);
                let Some(job) = self.jobs.get_mut(&job_id) else {
                    return;
                };
                for rep in &report.items {
                    if let Some(&idx) = job.by_item_id.get(&rep.item) {
                        job.items[idx] = final_item(&job.items[idx], &rep.outcome);
                    }
                }
                for it in &mut job.items {
                    if matches!(
                        it.state,
                        FullTextItemState::Queued
                            | FullTextItemState::Searching
                            | FullTextItemState::Downloading
                    ) {
                        it.state = if job.cancelled {
                            FullTextItemState::Cancelled
                        } else {
                            FullTextItemState::Failed
                        };
                        it.message = Some(if job.cancelled {
                            "Cancelled".to_owned()
                        } else {
                            "No result from the engine".to_owned()
                        });
                    }
                }
                job.done = true;
            }

            fn on_save_pdf(
                &mut self,
                req: &SavePdfReq,
                bodies: &mut BodyStore,
            ) -> Result<Value, OpError> {
                let key_of = &*self.key_of;
                let key_lookup = |item_id: ItemId| -> Option<String> {
                    key_of.values().find_map(|m| m.get(&item_id).cloned())
                };
                let res = save_pdf(
                    SavePdfCtx {
                        db: self.db,
                        fs: self.fs,
                        clock: self.clock,
                        db_file: self.db_file,
                        data_dir: self.data_dir,
                        base_dir: self.base_dir,
                        bodies,
                        key_of_item: &key_lookup,
                        ezproxy_suffix: self.ezproxy_suffix,
                        after_save: None,
                    },
                    req,
                )?;
                if let Some(after) = self.after_save.as_mut() {
                    after(&res.attachment_key);
                }
                Ok(serde_json::to_value(res).unwrap_or(Value::Null))
            }
        }

        let mut cb = BridgeCb {
            db,
            fs,
            clock,
            db_file: self.db_file.as_deref(),
            data_dir: &self.data_dir,
            base_dir: self.base_dir.as_deref(),
            ezproxy_suffix: &self.ezproxy_suffix,
            key_of: &mut self.key_of,
            jobs: &mut self.jobs,
            run_to_job: &mut self.run_to_job,
            after_save: after_save.take(),
        };

        self.runner.run_until_quiet(
            &mut wasm,
            &mut self.http_client,
            http_backend,
            &mut self.bodies,
            &mut self.state,
            fs,
            clock,
            bridge,
            Some(&inst_name),
            open_external,
            &mut cb,
            max_iterations,
        );

        self.wasm = Some(wasm);
    }

    pub fn get_job(&self, id: &str) -> Option<FullTextJob> {
        self.jobs.get(id).map(JobRec::snapshot)
    }

    pub fn cancel(&mut self, id: &str) -> bool {
        let Some(job) = self.jobs.get_mut(id) else {
            return false;
        };
        if job.done || job.run.is_none() {
            return true;
        }
        job.cancelled = true;
        if let Some(run) = job.run {
            self.runner.send(vec![Command::CancelRun { run }]);
        }
        true
    }

    pub fn settings_view(
        &self,
        fs: &dyn FsBackend,
        bridge: Option<&dyn BrowserBridge>,
    ) -> FullTextSettingsView {
        let st = self.settings(fs);
        let r = resolve_institution(st.institution.as_ref());
        FullTextSettingsView {
            institution: FullTextInstitution {
                id: r.id,
                name: r.name,
                realm: r.realm,
                openathens_domain: r.openathens_domain,
                shibboleth_entity_id: r.shibboleth_entity_id,
                proxy_prefix: r.proxy_prefix,
                login_mode: r.login_mode.map(|m| match m {
                    crate::fulltext::host::LoginMode::Window => "window".to_owned(),
                    crate::fulltext::host::LoginMode::Handoff => "handoff".to_owned(),
                }),
            },
            methods: r.methods.iter().map(|m| m.as_str().to_owned()).collect(),
            institutional: st.institutional != Some(false) && r.enabled,
            unpaywall_email: st.unpaywall_email.clone().unwrap_or_default(),
            concurrency: st.concurrency.unwrap_or(4),
            embedded_browser: bridge.is_some(),
            is_default_institution: st.institution.is_none(),
        }
    }

    pub fn update_settings(
        &mut self,
        fs: &dyn FsBackend,
        bridge: Option<&dyn BrowserBridge>,
        patch: &Value,
    ) -> CoreResult<FullTextSettingsView> {
        let Some(obj) = patch.as_object() else {
            return Err(CoreError::http(400, "settings must be an object"));
        };
        let mut next = self.settings(fs);
        if let Some(inst_val) = obj.get("institution") {
            if inst_val.is_null() {
                next.institution = None;
            } else {
                next.institution = Some(
                    normalize_institution(inst_val)
                        .map_err(|msg| CoreError::http(400, msg))?,
                );
            }
        }
        if let Some(v) = obj.get("institutional") {
            let Some(b) = v.as_bool() else {
                return Err(CoreError::http(400, "institutional must be a boolean"));
            };
            next.institutional = Some(b);
        }
        if let Some(v) = obj.get("unpaywallEmail") {
            let Some(raw) = v.as_str() else {
                return Err(CoreError::http(
                    400,
                    "unpaywallEmail is not a valid email address",
                ));
            };
            let email = raw.trim();
            if (!email.is_empty() && !is_valid_email(email)) || email.len() > 254 {
                return Err(CoreError::http(
                    400,
                    "unpaywallEmail is not a valid email address",
                ));
            }
            next.unpaywall_email = Some(email.to_owned());
        }
        if let Some(v) = obj.get("concurrency") {
            let n = v
                .as_i64()
                .filter(|&x| (1..=8).contains(&x))
                .ok_or_else(|| {
                    CoreError::http(400, "concurrency must be a whole number from 1 to 8")
                })?;
            next.concurrency = Some(n);
        }

        save_settings_with(fs, &self.data_dir, &next)
            .map_err(|e| CoreError::http(500, format!("could not save the settings: {e}")))?;
        if self.settings_override.is_some() {
            self.settings_override = Some(next);
        }
        if self.runner.active_runs() == 0 {
            self.configure(fs, bridge.is_some());
        }
        Ok(self.settings_view(fs, bridge))
    }

    pub fn search_institutions(
        &self,
        q: &str,
        http: Option<&dyn HttpBackend>,
    ) -> Vec<FullTextInstitutionHit> {
        let query = q.trim();
        let mut hits: Vec<FullTextInstitutionHit> = search_presets(query)
            .into_iter()
            .map(|p| FullTextInstitutionHit {
                id: Some(p.id),
                name: p.name,
                openathens_domain: p.openathens_domain,
                shibboleth_entity_id: p.shibboleth_entity_id,
                proxy_prefix: p.proxy_prefix,
                methods: p.methods.into_iter().map(|m| m.as_str().to_owned()).collect(),
                source: "preset".to_owned(),
            })
            .collect();

        if query.chars().count() < 3 {
            return hits;
        }
        let Some(http) = http else {
            return hits;
        };
        let known: HashSet<String> = hits
            .iter()
            .filter_map(|h| h.shibboleth_entity_id.clone())
            .collect();
        let mut headers = BTreeMap::new();
        headers.insert("Accept".to_owned(), "application/json".to_owned());
        let url = format!(
            "https://md.seamlessaccess.org/entities/?q={}",
            encode_uri_component(query)
        );
        if let Ok(resp) = http.send(HttpRequest {
            method: "GET".to_owned(),
            url,
            headers,
            body: None,
            timeout_ms: Some(3000),
        }) && (200..300).contains(&resp.status)
            && let Ok(json) = serde_json::from_slice::<Value>(&resp.body)
        {
            for h in parse_federation_search(&json) {
                if known.contains(&h.shibboleth_entity_id) {
                    continue;
                }
                hits.push(FullTextInstitutionHit {
                    id: None,
                    name: h.name,
                    openathens_domain: None,
                    shibboleth_entity_id: Some(h.shibboleth_entity_id),
                    proxy_prefix: None,
                    methods: vec!["saml".to_owned()],
                    source: "federation".to_owned(),
                });
            }
        }
        hits
    }

    fn institution_now(&self, fs: &dyn FsBackend) -> (serde_json::Map<String, Value>, crate::fulltext::host::ResolvedInstitution, EngineInstitution) {
        let s = self.settings(fs);
        let cfg = build_engine_config(&s, BuildOptions { embedded_browser: true });
        let r = resolve_institution(s.institution.as_ref());
        let engine: EngineInstitution =
            serde_json::from_value(Value::Object(cfg.institution.clone())).unwrap_or_else(|_| r.engine.clone());
        (cfg.inst, r, engine)
    }

    pub fn sign_in_status(
        &mut self,
        fs: &dyn FsBackend,
        clock: &dyn Clock,
        bridge: Option<&dyn BrowserBridge>,
    ) -> FullTextSignInStatus {
        let (_, r, _) = self.institution_now(fs);
        let methods: Vec<String> = r.methods.iter().map(|m| m.as_str().to_owned()).collect();
        let mut out = FullTextSignInStatus {
            available: bridge.is_some(),
            signed_in: false,
            realm: Some(r.realm.clone()),
            institution: Some(r.name.clone()),
            methods: Some(methods),
        };
        if bridge.is_none() || !r.enabled {
            return out;
        }
        let now_ms = clock.now_ms();
        if self.runner.login.signed_in(now_ms) {
            out.signed_in = true;
            return out;
        }
        out.signed_in = self.session_cookies_present(fs, clock, bridge);
        if out.signed_in {
            self.runner.login.mark_signed_in(now_ms);
        }
        out
    }

    pub fn sign_in(
        &mut self,
        fs: &dyn FsBackend,
        clock: &dyn Clock,
        bridge: Option<&dyn BrowserBridge>,
        open_external: Option<&dyn Fn(&str)>,
    ) -> CoreResult<FullTextSignInResult> {
        let (inst_cfg, r, engine) = self.institution_now(fs);
        let name = if engine.name.is_empty() {
            r.name.clone()
        } else {
            engine.name.clone()
        };
        if bridge.is_none() {
            return Ok(FullTextSignInResult {
                result: "unavailable".to_owned(),
                institution: name,
                ca_error: None,
            });
        }
        let target = if r.enabled {
            warmup_target(&engine)
        } else {
            None
        };
        let Some(target) = target else {
            return Ok(FullTextSignInResult {
                result: "no_method".to_owned(),
                institution: name,
                ca_error: None,
            });
        };
        let Some(mut wasm) = self.wasm.take() else {
            return Err(CoreError::http(500, "Find Full Text could not start: engine missing"));
        };
        let secs = inst_cfg
            .get("login_timeout_sec")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let timeout_ms = secs.saturating_mul(1000);
        let mut env = LoginEnv {
            bridge,
            wasm: &mut wasm,
            bodies: &mut self.bodies,
            fs,
            clock,
            institution_name: Some(&name),
            open_external,
            poll_ms: None,
            linger_ms: None,
            standby_ms: None,
            cancelled: None,
        };
        let res = self
            .runner
            .login
            .warm_up(&target.url, &target.realm, timeout_ms, &mut env);
        self.wasm = Some(wasm);
        Ok(FullTextSignInResult {
            result: res.result,
            institution: name,
            ca_error: res.ca_error,
        })
    }

    fn session_cookies_present(
        &self,
        fs: &dyn FsBackend,
        clock: &dyn Clock,
        bridge: Option<&dyn BrowserBridge>,
    ) -> bool {
        let Some(bridge) = bridge else {
            return false;
        };
        let (_, r, engine) = self.institution_now(fs);
        if !r.enabled {
            return false;
        }
        let now_sec = (clock.now_ms() as f64) / 1000.0;
        for host in session_hosts(&engine) {
            if let Ok(cookies) = bridge.cookies_for(&format!("https://{host}/"))
                && cookies
                    .iter()
                    .any(|c| c.expires.is_none_or(|exp| exp > now_sec))
            {
                return true;
            }
        }
        false
    }

    pub fn dispose(&mut self, fs: &dyn FsBackend) {
        self.runner.dispose(&mut self.bodies, fs);
        self.bodies.release_all(fs, None);
    }
}

fn is_valid_email(s: &str) -> bool {
    let mut parts = s.split('@');
    let Some(local) = parts.next() else {
        return false;
    };
    let Some(domain) = parts.next() else {
        return false;
    };
    if parts.next().is_some() || local.is_empty() || domain.is_empty() {
        return false;
    }
    if local.chars().any(char::is_whitespace) || domain.chars().any(char::is_whitespace) {
        return false;
    }
    let Some(dot) = domain.find('.') else {
        return false;
    };
    dot > 0 && dot + 1 < domain.len()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use zn_db::db::libraries::upsert_group_library;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use crate::fulltext::wasm::{EngineBridgeError, FulltextEngineBackend};
    use zn_base::traits::HttpResponse;

    mod parity;

    struct TestClock(i64);
    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            self.0
        }
        fn now_iso(&self) -> String {
            "2026-01-01T00:00:00Z".to_owned()
        }
    }

    #[derive(Default)]
    struct MemFs(RefCell<HashMap<String, Vec<u8>>>);
    impl FsBackend for MemFs {
        fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
            self.0
                .borrow()
                .get(path)
                .cloned()
                .ok_or_else(|| CoreError::Io(format!("missing: {path}")))
        }
        fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
            self.0.borrow_mut().insert(path.to_owned(), data.to_vec());
            Ok(())
        }
        fn exists(&self, path: &str) -> bool {
            self.0.borrow().contains_key(path)
        }
        fn remove_file(&self, path: &str) -> CoreResult<()> {
            self.0.borrow_mut().remove(path);
            Ok(())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, dir: &str) -> CoreResult<Vec<String>> {
            let prefix = format!("{}/", dir.trim_end_matches('/'));
            Ok(self
                .0
                .borrow()
                .keys()
                .filter_map(|k| k.strip_prefix(&prefix).map(str::to_owned))
                .collect())
        }
        fn file_size(&self, path: &str) -> CoreResult<u64> {
            Ok(self.0.borrow().get(path).map_or(0, |v| v.len() as u64))
        }
    }

    struct MockHttp<F>(F);
    impl<F: Fn(&HttpRequest) -> CoreResult<HttpResponse>> HttpBackend for MockHttp<F> {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            (self.0)(&req)
        }
    }

    struct ScriptedEngine {
        steps: VecDeque<String>,
    }
    impl FulltextEngineBackend for ScriptedEngine {
        fn step_json(&mut self, _in_json: &str) -> Result<String, EngineBridgeError> {
            let next = self
                .steps
                .pop_front()
                .unwrap_or_else(|| r#"{"ok":{"effects":[],"next_timer":null,"more":false,"ignored":[],"stats":{}}}"#.to_owned());
            Ok(next)
        }
        fn inspect_json(&mut self, _meta: &str, _body: &[u8]) -> Result<String, EngineBridgeError> {
            Ok(r#"{"ok":{"expect":"pdf"}}"#.to_owned())
        }
        fn login_state_json(&mut self, _url: &str, _html: &str) -> Result<String, EngineBridgeError> {
            Ok(r#"{"ok":{"state":"pending"}}"#.to_owned())
        }
        fn reset_engine(&mut self) -> Result<(), EngineBridgeError> {
            Ok(())
        }
        fn reinit_engine(&mut self) -> Result<(), EngineBridgeError> {
            Ok(())
        }
        fn reinit_pure(&mut self) -> Result<(), EngineBridgeError> {
            Ok(())
        }
    }

    #[test]
    fn storable_url_and_base_name_match_zotero_rules() {
        assert!(is_storable_url("https://example.org/paper.pdf", "kcl.idm.oclc.org"));
        assert!(!is_storable_url("ftp://example.org/paper.pdf", ""));
        assert!(!is_storable_url("https://login.kcl.idm.oclc.org/paper.pdf", "kcl.idm.oclc.org"));
        assert!(!is_storable_url("https://go.openathens.net/redirector/kcl.ac.uk?url=x", ""));
        assert!(!is_storable_url("https://idp.edu/sso?SAMLRequest=abc", ""));

        let data = serde_json::json!({
            "creators": [{ "creatorType": "author", "lastName": "Moher", "firstName": "David" }],
            "date": "2009-07-21",
            "title": "Cold-stored: whole/blood?"
        });
        assert_eq!(base_name_for(&data), "Moher - 2009 - Cold-stored wholeblood");
    }

    #[test]
    fn save_pdf_checks_permissions_and_creates_attachment_in_group_library() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::default();
        let clock = TestClock(1_700_000_000_000);
        let g = upsert_group_library(
            &db,
            &zn_db::db::libraries::GroupInfo {
                group_id: 57,
                name: "Group 57".into(),
                editable: true,
                files_editable: false,
                version: 1,
            },
        )
        .unwrap()
        .id;

        db.execute(
            "INSERT INTO items(key, item_type, parent_key, library_id, title, data, date_added, date_modified)
             VALUES('PAR00001', 'journalArticle', NULL, ?, 'Shared', '{\"title\":\"Shared\"}', '2024-01-01', '2024-01-01')",
            &[SqlValue::Integer(g)],
        )
        .unwrap();

        let mut bodies = BodyStore::new("/mem/tmp");
        let slot = bodies.alloc_slot(&fs, clock.now_ms()).unwrap();
        fs.write_bytes(&slot.path, b"%PDF-1.4\nbody").unwrap();
        let body = bodies.put_file(slot.path, slot.dir, 13, Some(1));

        let req = SavePdfReq {
            item: 1,
            body,
            trim_prefix: 0,
            version: "published".into(),
            url_to_store: "https://example.org/a.pdf".into(),
            route: "oa".into(),
            source: "openalex".into(),
        };

        let err = save_pdf(
            SavePdfCtx {
                db: &db,
                fs: &fs,
                clock: &clock,
                db_file: None,
                data_dir: "/mem",
                base_dir: None,
                bodies: &mut bodies,
                key_of_item: &|_| Some("PAR00001".to_owned()),
                ezproxy_suffix: "",
                after_save: None,
            },
            &req,
        )
        .unwrap_err();
        assert_eq!(err.kind, OpErrKind::NotEditable);

        db.execute(
            "UPDATE libraries SET files_editable = 1 WHERE id = ?",
            &[SqlValue::Integer(g)],
        )
        .unwrap();

        let slot2 = bodies.alloc_slot(&fs, clock.now_ms()).unwrap();
        fs.write_bytes(&slot2.path, b"%PDF-1.4\nbody").unwrap();
        let body2 = bodies.put_file(slot2.path, slot2.dir, 13, Some(1));
        let mut req2 = req.clone();
        req2.body = body2;
        let saved = save_pdf(
            SavePdfCtx {
                db: &db,
                fs: &fs,
                clock: &clock,
                db_file: None,
                data_dir: "/mem",
                base_dir: None,
                bodies: &mut bodies,
                key_of_item: &|_| Some("PAR00001".to_owned()),
                ezproxy_suffix: "",
                after_save: None,
            },
            &req2,
        )
        .unwrap();

        let rows = db
            .query_rows(
                "SELECT library_id FROM items WHERE key = ?",
                &[SqlValue::Text(saved.attachment_key)],
            )
            .unwrap();
        assert_eq!(rows[0].get_i64("library_id"), Some(g));
    }

    #[test]
    fn service_settings_search_and_end_to_end_oa_flow() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::default();
        let clock = TestClock(1_700_000_000_000);

        db.execute(
            "INSERT INTO items(key, item_type, parent_key, library_id, title, data, date_added, date_modified)
             VALUES('ITEM0001', 'journalArticle', NULL, 1, 'Cold-stored whole blood',
             '{\"title\":\"Cold-stored whole blood\",\"DOI\":\"10.1371/journal.pmed.1000097\",\"date\":\"2009-07-21\",\"creators\":[{\"creatorType\":\"author\",\"lastName\":\"Moher\",\"firstName\":\"David\"}]}',
             '2024-01-01', '2024-01-01')",
            &[],
        )
        .unwrap();

        // Step 1 (configure+start_run): emit http effect for PDF
        // Step 2 (after http completion): emit save_pdf effect
        // Step 3 (after save_pdf completion): emit run_finished
        let step1 = r#"{"ok":{"effects":[{"type":"http","op":10,"run":1,"item":1,"route":"oa","req":{"method":"get","url":"https://oa.example.test/paper.pdf","headers":{},"ua":"default","timeout_ms":5000,"follow_redirects":true,"max_bytes":100000},"retain":"pdf","inspect":{"expect":"pdf"}}],"next_timer":null,"more":false,"ignored":[],"stats":{}}}"#;
        let step2 = r#"{"ok":{"effects":[{"type":"save_pdf","op":11,"run":1,"item":1,"req":{"item":1,"body":{"handle":1,"len":14},"trim_prefix":0,"version":"published","url_to_store":"https://oa.example.test/paper.pdf","route":"oa","source":"openalex"}}],"next_timer":null,"more":false,"ignored":[],"stats":{}}}"#;
        let step3 = r#"{"ok":{"effects":[{"type":"run_finished","run":1,"report":{"run":1,"counts":{"saved":1},"items":[{"item":1,"key":"1/ITEM0001","outcome":{"kind":"saved","route":"oa","source":"openalex","version":"published","url":"https://oa.example.test/paper.pdf","attachment_key":"1/SAVE0001"}}],"ledger":{}}}],"next_timer":null,"more":false,"ignored":[],"stats":{}}}"#;

        let engine = ScriptedEngine {
            steps: VecDeque::from([step1.into(), step2.into(), step3.into()]),
        };
        let mut svc = FulltextService::new(
            &fs,
            "/mem/data",
            None,
            None,
            None,
            Some(WasmHost::new(Box::new(engine))),
        );

        // Settings update & persistence
        let view = svc
            .update_settings(
                &fs,
                None,
                &serde_json::json!({
                    "unpaywallEmail": "me@example.edu",
                    "concurrency": 6,
                    "institution": { "id": "ucl" }
                }),
            )
            .unwrap();
        assert_eq!(view.institution.id, "ucl");
        assert_eq!(view.concurrency, 6);
        assert_eq!(view.unpaywall_email, "me@example.edu");
        assert!(!view.is_default_institution);

        // Bad settings rejected with 400
        assert!(svc.update_settings(&fs, None, &serde_json::json!({ "concurrency": 99 })).is_err());
        assert!(svc.update_settings(&fs, None, &serde_json::json!({ "unpaywallEmail": "bad" })).is_err());

        // Search institutions (presets + federation)
        let fed_http = MockHttp(|req: &HttpRequest| {
            assert!(req.url.contains("md.seamlessaccess.org"));
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: br#"[{"type":"idp","entityID":"https://ox.test/idp","title":"Oxford Test"}]"#.to_vec(),
            })
        });
        let hits = svc.search_institutions("oxford", Some(&fed_http));
        assert!(hits.iter().any(|h| h.source == "preset" && h.id.as_deref() == Some("oxford")));
        assert!(hits.iter().any(|h| h.source == "federation" && h.name == "Oxford Test"));

        // Run find full text
        let job_id = svc
            .start(&db, &fs, &clock, None, &["ITEM0001".into(), "MISSING1".into()], true)
            .unwrap();
        let pdf_http = MockHttp(|_: &HttpRequest| {
            let mut h = BTreeMap::new();
            h.insert("content-type".into(), "application/pdf".into());
            Ok(HttpResponse {
                status: 200,
                headers: h,
                body: b"%PDF-1.4\nhello".to_vec(),
            })
        });
        let mut extracted = Vec::new();
        let mut after = |k: &str| extracted.push(k.to_owned());
        svc.drive(&db, &fs, &pdf_http, &clock, None, Some(&mut after), None, 16);

        let job = svc.get_job(&job_id).unwrap();
        assert!(job.done);
        assert_eq!(job.items.len(), 2);
        assert_eq!(job.items[0].key, "MISSING1");
        assert_eq!(job.items[0].state, FullTextItemState::Failed);
        assert_eq!(job.items[1].key, "ITEM0001");
        assert_eq!(job.items[1].state, FullTextItemState::Attached);
        assert_eq!(job.items[1].source.as_deref(), Some("OpenAlex"));
        assert_eq!(extracted.len(), 1);
    }
}
