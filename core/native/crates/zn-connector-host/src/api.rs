//! The `"api"` host method (`connector-host/src/api.ts`):
//! deny-by-default allowlist + safe dispatch of `/api/*` requests over `zn_core`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use serde_json::{json, Map, Value};
use zn_core::additems::api::{handle_add_items_api, AddFileEnv};
use zn_ops::import::{import_text_into_library, ImportDuplicatePolicy, ImportTextRequest};
use zn_core::additems::duplicate::duplicate_item_with_fs;
use zn_core::bbt::export_bibtex::{BbtExportItem, BibOptions};
use zn_core::bbt::formula::{
    compile, formula_config_from_settings, generate, valid_postfix, MARK,
};
use zn_core::bbt::text::{parse_extra, strip_citation_key_line};
use zn_core::bbt::types::{BbtExportFormat, BbtSettings};
use zn_core::connector::handlers::{is_busy_error, DisabledHttpBackend};
use zn_core::connector::state::global_state;
use zn_core::connector::ui::handle_ui_api;
use zn_core::db::annotations::{delete_annotations, get_annotations, upsert_annotations_value};
use zn_core::db::attachments::get_attachment_with_base;
use zn_core::db::collections::{
    add_items_to_collection, create_collection, delete_collection, list_collections,
    remove_items_from_collection, update_collection_value, CreateCollectionOptions,
};
use zn_core::db::items::{
    add_related, create_item, get_item_detail, item_index, list_item_groups, list_items,
    lookup_existing_item, patch_item, remove_related, CreateItemOptions, ExtraFilter,
    ListOptions, LookupItemQuery,
};
use zn_core::db::libraries::{list_libraries, resolve_library, resolve_library_str, USER_LIBRARY};
use zn_core::db::rusqlite_backend::RusqliteBackend;
use zn_core::db::tags::{add_tags, get_tag_colors, list_tags, remove_tags, set_tag_colors};
use zn_core::db::view_state::{get_view_state, put_view_state};
use zn_core::duplicates::{
    detect_duplicates, ensure_duplicates_schema, get_duplicate_set_details, mark_not_duplicates,
    merge_duplicate_items, DetectOptions, MergeDuplicatesInput,
};
use zn_core::error::{CoreError, CoreResult};
use zn_core::files::replace::{
    parse_replace_json_body, replace_attachment_file_bytes, ReplaceHooks,
};
use zn_core::files::storage::{
    configured_zotero_data_dir, effective_base_dir, guess_content_type, own_storage_dir,
    read_config, NativeFs,
};
use zn_core::fulltext::api::{handle_fulltext_api, FulltextApiCtx};
use zn_core::fulltext::service::FulltextService;
use zn_core::io::export::export_items_json;
use zn_core::maintenance::{
    automatic_tags, delete_automatic_tags, delete_tags, erase_items, now_ms, rename_files,
    rename_tag, trash_counts, trashed_keys, with_descendants,
};
use zn_core::references::api::{handle_references_api, ReferencesHooks};
use zn_core::references::sources::{NetOptions, ResolveOptions};
use zn_core::schema::get_schema;
use zn_core::search::fts::{index_item, search_items, SearchOpts};
use zn_core::searches::eval::{compile_search_now, normalize_search};
use zn_core::searches::store::{
    create_saved_search, delete_saved_search, ensure_search_schema, get_saved_search,
    list_saved_searches, update_saved_search, SystemClock,
};
use zn_core::searches::types::SearchDefinition;
use zn_core::websync::push::pending_count;
use zn_core::traits::{SqlBackend, SqlValue};
use zn_core::types::{ApiRequest, ApiResponse};
use zn_core::zport::bbt_rpc::{
    export_better_format, format_picks, get_bbt_settings, get_key_infos, refresh_keys, Pick,
};

const BUSY_MESSAGE: &str =
    "The Zinc library is busy (another program is writing to it). Try again in a moment.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyKind {
    None,
    Json,
    JsonOrForm,
}

#[derive(Debug, Clone, Copy)]
pub struct Rule {
    pub methods: &'static [&'static str],
    pub path: &'static str,
    pub query: &'static [&'static str],
    pub body: BodyKind,
    pub allow_keys: &'static [&'static str],
}

const ITEM_QUERY: &[&str] = &[
    "library",
    "collection",
    "tag",
    "q",
    "sort",
    "dir",
    "then",
    "limit",
    "offset",
    "search",
    "qmode",
    "unfiled",
    "publications",
    "trash",
    "fields",
    "include",
];

const ITEM_GROUPS_QUERY: &[&str] = &[
    "library",
    "collection",
    "tag",
    "q",
    "sort",
    "dir",
    "then",
    "limit",
    "offset",
    "search",
    "qmode",
    "unfiled",
    "publications",
    "trash",
    "fields",
    "include",
    "by",
];

const ITEM_INDEX_QUERY: &[&str] = &[
    "library",
    "collection",
    "tag",
    "q",
    "sort",
    "dir",
    "then",
    "limit",
    "offset",
    "search",
    "qmode",
    "unfiled",
    "publications",
    "trash",
    "fields",
    "include",
    "key",
];

const GET: &[&str] = &["GET"];
const POST: &[&str] = &["POST"];

const fn r(methods: &'static [&'static str], path: &'static str) -> Rule {
    Rule {
        methods,
        path,
        query: &[],
        body: BodyKind::Json,
        allow_keys: &[],
    }
}

const fn rq(
    methods: &'static [&'static str],
    path: &'static str,
    query: &'static [&'static str],
) -> Rule {
    Rule {
        methods,
        path,
        query,
        body: BodyKind::Json,
        allow_keys: &[],
    }
}

const fn r_none(methods: &'static [&'static str], path: &'static str) -> Rule {
    Rule {
        methods,
        path,
        query: &[],
        body: BodyKind::None,
        allow_keys: &[],
    }
}

/// Every `(method, route)` the browser library and reader call.
pub const ROUTES: &[Rule] = &[
    // library
    r(GET, "libraries"),
    r(GET, "schema"),
    rq(GET, "tags", &["library"]),
    r(&["GET", "PUT"], "tag-colors"),
    rq(GET, "search", &["q", "limit", "offset", "library"]),
    // items
    rq(GET, "items", ITEM_QUERY),
    r(POST, "items"),
    rq(GET, "items/groups", ITEM_GROUPS_QUERY),
    rq(GET, "items/index", ITEM_INDEX_QUERY),
    rq(GET, "items/lookup", &["url", "canonicalUrl", "doi", "pmid", "arxiv", "library"]),
    r(&["GET", "PATCH"], "items/:key"),
    r_none(POST, "items/:key/duplicate"),
    r(&["POST", "DELETE"], "items/:key/tags"),
    r(&["POST", "DELETE"], "items/:key/related"),
    // collections
    rq(GET, "collections", &["library"]),
    r(POST, "collections"),
    r(&["PATCH"], "collections/:key"),
    r_none(&["DELETE"], "collections/:key"),
    r(&["POST", "DELETE"], "collections/:key/items"),
    // saved searches
    r(&["GET", "POST"], "searches"),
    Rule {
        methods: POST,
        path: "searches/run",
        query: &[],
        body: BodyKind::Json,
        allow_keys: &["dir"],
    },
    r(&["GET", "PATCH", "DELETE"], "searches/:key"),
    // attachments
    r(&["GET", "HEAD", "PUT"], "attachments/:key/file"),
    r(&["GET", "PUT", "DELETE"], "attachments/:key/annotations"),
    r(&["GET", "PUT"], "attachments/:key/view-state"),
    // UI selection
    r(&["GET", "POST"], "ui/selection"),
    // duplicates
    rq(GET, "duplicates", &["summary", "library"]),
    rq(GET, "duplicates/set", &["keys"]),
    r(POST, "duplicates/merge"),
    r(POST, "duplicates/not-duplicates"),
    // maintenance
    rq(GET, "maintenance/trash", &["olderThanDays", "library"]),
    rq(GET, "maintenance/tags/automatic", &["library"]),
    r(POST, "maintenance/empty-trash"),
    r(POST, "maintenance/erase"),
    r(POST, "maintenance/erase/preview"),
    r(POST, "maintenance/tags/rename"),
    r(POST, "maintenance/tags/delete"),
    r(POST, "maintenance/tags/delete-automatic"),
    r(POST, "maintenance/rename-files"),
    // adding
    r(POST, "add/url"),
    r(POST, "add/identifier"),
    r(POST, "add/link"),
    r(POST, "add/create-parent"),
    r(POST, "add/retrieve-metadata"),
    r(POST, "add/inspect-pdf"),
    Rule {
        methods: POST,
        path: "add/file",
        query: &[],
        body: BodyKind::JsonOrForm,
        allow_keys: &[],
    },
    // io / translate
    r(POST, "io/import"),
    r(POST, "io/export"),
    r(POST, "translate/web"),
    r(POST, "translate/web/select"),
    r(POST, "translate/import"),
    r(POST, "translate/export"),
    rq(GET, "translate/import-formats", &["all"]),
    rq(GET, "translate/export-formats", &["all"]),
    r(GET, "translators/status"),
    r(POST, "translators/sync"),
    rq(GET, "browser/db", &["raw"]),
    // citations
    r(&["GET", "PUT"], "cite/settings"),
    rq(
        GET,
        "cite/styles",
        &["q", "format", "field", "installed", "quick", "limit", "offset"],
    ),
    r(POST, "cite/styles/install"),
    rq(GET, "cite/styles/preview", &["id", "items", "locale"]),
    r_none(&["DELETE"], "cite/styles/:style"),
    r(POST, "cite/format"),
    // references
    rq(GET, "references/lookup", &["doi", "title"]),
    r(POST, "references/add"),
    rq(GET, "references/:key", &["refresh"]),
    // fulltext
    r(POST, "fulltext/find"),
    r(GET, "fulltext/jobs/:id"),
    r_none(POST, "fulltext/jobs/:id/cancel"),
    // Better BibTeX
    r(&["GET", "POST"], "bbt/settings"),
    r(POST, "bbt/formula"),
    rq(GET, "bbt/keys", &["items"]),
    r(POST, "bbt/pin"),
    r(POST, "bbt/unpin"),
    r(POST, "bbt/refresh"),
    r(POST, "bbt/cite"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: u16,
    pub error: String,
}

fn refuse(status: u16, error: impl Into<String>) -> Refusal {
    Refusal {
        status,
        error: error.into(),
    }
}

#[derive(Debug, Clone)]
pub struct ApiRoute {
    pub method: String,
    pub url: String,
    pub canonical_path: String,
    pub query: BTreeMap<String, String>,
    pub rule: &'static Rule,
}

fn is_valid_key_seg(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn is_valid_id_seg(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_style_seg(s: &str) -> bool {
    let mut b = s.bytes();
    let Some(first) = b.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && s.len() <= 121
        && b.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn matches_rule(rule_path: &str, segments: &[String]) -> bool {
    let parts: Vec<&str> = rule_path.split('/').collect();
    if parts.len() != segments.len() {
        return false;
    }
    parts.iter().zip(segments.iter()).all(|(&p, s)| match p {
        ":key" => is_valid_key_seg(s),
        ":id" => is_valid_id_seg(s),
        ":style" => is_valid_style_seg(s),
        _ => p == s,
    })
}

fn decode_uri_component_strict(s: &str) -> Result<String, ()> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(());
            }
            let hi = (bytes[i + 1] as char).to_digit(16).ok_or(())?;
            let lo = (bytes[i + 2] as char).to_digit(16).ok_or(())?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(char::from_digit((b >> 4) as u32, 16).unwrap().to_ascii_uppercase());
            out.push(char::from_digit((b & 0xf) as u32, 16).unwrap().to_ascii_uppercase());
        }
    }
    out
}

fn encode_form_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b == b' ' {
            out.push('+');
        } else if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'*') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(char::from_digit((b >> 4) as u32, 16).unwrap().to_ascii_uppercase());
            out.push(char::from_digit((b & 0xf) as u32, 16).unwrap().to_ascii_uppercase());
        }
    }
    out
}

fn is_control_char(c: char) -> bool {
    let u = c as u32;
    u <= 0x1f || u == 0x7f
}

fn parse_path(raw: Option<&str>) -> Result<(Vec<String>, Vec<(String, String)>), Refusal> {
    let Some(raw) = raw else {
        return Err(refuse(400, "malformed path"));
    };
    if raw.len() > 16_384 {
        return Err(refuse(400, "malformed path"));
    }
    if !raw.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(refuse(400, "malformed path"));
    }
    if raw.contains('\\') || raw.contains('#') {
        return Err(refuse(400, "malformed path"));
    }
    let (path_part, query_part) = match raw.split_once('?') {
        Some((p, q)) => (p, q),
        None => (raw, ""),
    };
    if path_part != "/api" && !path_part.starts_with("/api/") {
        return Err(refuse(400, "not an /api path"));
    }

    let mut segments = Vec::new();
    for s in path_part[1..].split('/').skip(1) {
        if s.is_empty() || s == "." || s == ".." {
            return Err(refuse(400, "malformed path"));
        }
        let d = decode_uri_component_strict(s).map_err(|()| refuse(400, "malformed path"))?;
        if d.is_empty()
            || d == "."
            || d == ".."
            || d.contains('/')
            || d.contains('\\')
            || d.chars().any(is_control_char)
        {
            return Err(refuse(400, "malformed path"));
        }
        segments.push(d);
    }

    let mut pairs = Vec::new();
    if !query_part.is_empty() {
        for part in query_part.split('&') {
            if part.is_empty() {
                continue;
            }
            let (raw_name, raw_val) = match part.split_once('=') {
                Some((n, v)) => (n, v),
                None => (part, ""),
            };
            let name = decode_uri_component_strict(&raw_name.replace('+', " "))
                .map_err(|()| refuse(400, "malformed path"))?;
            let value = decode_uri_component_strict(&raw_val.replace('+', " "))
                .map_err(|()| refuse(400, "malformed path"))?;
            if name.contains('\0') || value.contains('\0') {
                return Err(refuse(400, "malformed path"));
            }
            pairs.push((name, value));
        }
    }

    Ok((segments, pairs))
}

pub fn resolve_api(method: &str, raw_path: Option<&str>) -> Result<ApiRoute, Refusal> {
    let (segments, pairs) = parse_path(raw_path)?;
    let named: Vec<&'static Rule> = ROUTES
        .iter()
        .filter(|r| matches_rule(r.path, &segments))
        .collect();
    let rule = named
        .iter()
        .copied()
        .find(|r| r.methods.contains(&method))
        .ok_or_else(|| {
            if named.is_empty() {
                refuse(403, "not available in the browser library")
            } else {
                refuse(405, "method not allowed")
            }
        })?;

    let mut seen = HashSet::new();
    let mut query = BTreeMap::new();
    for (name, val) in &pairs {
        if !rule.query.contains(&name.as_str()) || !seen.insert(name.as_str()) {
            return Err(refuse(400, format!("query parameter not accepted here: {name}")));
        }
        query.insert(name.clone(), val.clone());
    }

    let enc_segs: Vec<String> = segments.iter().map(|s| encode_uri_component(s)).collect();
    let canonical_path = format!("/api/{}", enc_segs.join("/"));
    let search: String = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", encode_form_component(k), encode_form_component(v)))
        .collect::<Vec<_>>()
        .join("&");
    let url = if search.is_empty() {
        format!("http://127.0.0.1{canonical_path}")
    } else {
        format!("http://127.0.0.1{canonical_path}?{search}")
    };

    Ok(ApiRoute {
        method: method.to_owned(),
        url,
        canonical_path,
        query,
        rule,
    })
}

pub fn api_refusal(method: &str, raw_path: &str) -> Option<String> {
    match resolve_api(&method.to_ascii_uppercase(), Some(raw_path)) {
        Ok(_) => None,
        Err(r) => Some(r.error),
    }
}

fn is_local_path_key(norm: &str) -> bool {
    matches!(
        norm,
        "path"
            | "basepath"
            | "dir"
            | "localpath"
            | "filepath"
            | "folder"
            | "directory"
            | "dirpath"
            | "destination"
            | "outdir"
            | "outputdir"
            | "outputpath"
            | "targetpath"
            | "targetdir"
            | "sourcepath"
    )
}

fn norm_key(k: &str) -> String {
    let mut out = String::with_capacity(k.len());
    for ch in k.chars() {
        if ch.is_whitespace() || ch == '_' || ch == '-' {
            continue;
        }
        for lc in ch.to_lowercase() {
            out.push(lc);
        }
    }
    out
}

fn is_linked_file_str(k: &str, v: &str) -> bool {
    let n = norm_key(k);
    (n == "mode" || n == "linkmode") && v.trim().eq_ignore_ascii_case("linked_file")
}

fn is_linked_file(k: &str, v: &Value) -> bool {
    v.as_str().is_some_and(|s| is_linked_file_str(k, s))
}

pub fn local_path_field(v: &Value, depth: usize, allow: &[&str]) -> Option<String> {
    if depth > 64 {
        return Some("(nested too deeply)".to_owned());
    }
    match v {
        Value::Array(arr) => {
            for x in arr {
                if let Some(f) = local_path_field(x, depth + 1, &[]) {
                    return Some(f);
                }
            }
            None
        }
        Value::Object(map) => {
            for (k, x) in map {
                let allowed = depth == 0 && allow.contains(&k.as_str());
                if (is_local_path_key(&norm_key(k)) && !allowed) || is_linked_file(k, x) {
                    return Some(k.clone());
                }
                if let Some(f) = local_path_field(x, depth + 1, &[]) {
                    return Some(f);
                }
            }
            None
        }
        _ => None,
    }
}

fn is_multipart(declared_type: Option<&str>) -> bool {
    declared_type
        .unwrap_or("")
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
}

fn extract_boundary(ct: &str) -> Option<String> {
    for part in ct.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("boundary")
        {
            let val = v.trim().trim_matches('"');
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn find_header_end(part: &[u8]) -> Option<(usize, usize)> {
    for i in 0..part.len() {
        if part[i..].starts_with(b"\r\n\r\n") {
            return Some((i, 4));
        }
        if part[i..].starts_with(b"\n\n") {
            return Some((i, 2));
        }
    }
    None
}

/// Split `s` on `;` outside double-quoted strings (backslash escapes honoured inside quotes).
fn split_params(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut in_q, mut esc) = (0, false, false);
    for (i, c) in s.char_indices() {
        if esc {
            esc = false;
        } else if in_q && c == '\\' {
            esc = true;
        } else if c == '"' {
            in_q = !in_q;
        } else if c == ';' && !in_q {
            out.push(&s[start..i]);
            start = i + 1;
        }
    }
    out.push(&s[start..]);
    out
}

fn unquote_param(v: &str) -> String {
    let v = v.trim();
    let Some(inner) = v.strip_prefix('"').and_then(|r| r.strip_suffix('"')) else {
        return v.to_owned();
    };
    let mut out = String::with_capacity(inner.len());
    let mut esc = false;
    for c in inner.chars() {
        if esc {
            out.push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_content_disposition(hdr_str: &str) -> Option<(String, bool)> {
    for line in hdr_str.lines() {
        if line.to_ascii_lowercase().starts_with("content-disposition:") {
            let mut name: Option<String> = None;
            let mut has_filename = false;
            for seg in split_params(line) {
                let t = seg.trim();
                if let Some((k, v)) = t.split_once('=') {
                    let kl = k.trim().to_ascii_lowercase();
                    if kl == "name" {
                        // First `name` wins; later duplicates are ignored.
                        if name.is_none() {
                            name = Some(unquote_param(v));
                        }
                    } else if kl == "filename" {
                        has_filename = true;
                    }
                }
            }
            return name.map(|n| (n, has_filename));
        }
    }
    None
}

fn check_multipart_fields(ct: &str, body: &[u8]) -> Result<Option<String>, ()> {
    let boundary = extract_boundary(ct).ok_or(())?;
    let delim = format!("--{boundary}").into_bytes();
    let first = find_bytes(body, &delim).ok_or(())?;
    let mut pos = first + delim.len();
    let mut saw_part = false;

    loop {
        if body[pos..].starts_with(b"--") {
            break;
        }
        let part_start = if body[pos..].starts_with(b"\r\n") {
            pos + 2
        } else if body[pos..].starts_with(b"\n") {
            pos + 1
        } else {
            return Err(());
        };
        let next = find_bytes(&body[part_start..], &delim).ok_or(())?;
        let mut part_end = part_start + next;
        if body[part_start..part_end].ends_with(b"\r\n") {
            part_end -= 2;
        } else if body[part_start..part_end].ends_with(b"\n") {
            part_end -= 1;
        }
        let part = &body[part_start..part_end];
        let (hdr_len, sep_len) = find_header_end(part).ok_or(())?;
        let hdr_str = std::str::from_utf8(&part[..hdr_len]).map_err(|_| ())?;
        let (name, is_file) = parse_content_disposition(hdr_str).ok_or(())?;
        saw_part = true;
        let val_bytes = &part[hdr_len + sep_len..];
        if is_local_path_key(&norm_key(&name)) {
            return Ok(Some(name));
        }
        if !is_file {
            let text = std::str::from_utf8(val_bytes).map_err(|_| ())?;
            if is_linked_file_str(&name, text) {
                return Ok(Some(name));
            }
        }
        pos = part_start + next + delim.len();
    }

    if !saw_part {
        return Err(());
    }
    Ok(None)
}

#[derive(Debug, Clone)]
pub struct CheckedBody {
    pub bytes: Vec<u8>,
    pub content_type: String,
}

pub fn check_body(
    rule: &Rule,
    bytes: &[u8],
    declared_type: Option<&str>,
) -> Result<Option<CheckedBody>, Refusal> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let form = rule.body == BodyKind::JsonOrForm && is_multipart(declared_type);
    let content_type = if form {
        declared_type.unwrap_or("multipart/form-data").to_owned()
    } else {
        "application/json".to_owned()
    };

    let field = if form {
        check_multipart_fields(&content_type, bytes)
            .map_err(|()| refuse(400, "the request body could not be read as a form"))?
    } else {
        let val: Value = serde_json::from_slice(bytes)
            .map_err(|_| refuse(400, "the request body could not be read as JSON"))?;
        local_path_field(&val, 0, rule.allow_keys)
    };

    if let Some(f) = field {
        return Err(refuse(
            403,
            format!(
                "not available in the browser library: `{f}` names a file or folder on this computer. Upload the file instead."
            ),
        ));
    }

    Ok(Some(CheckedBody {
        bytes: bytes.to_vec(),
        content_type,
    }))
}

#[derive(Debug, Clone)]
pub struct ApiCall {
    pub http: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct ApiResult {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

fn header_ci<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn out_json(status: u16, body: &Value) -> ApiResult {
    let mut headers = BTreeMap::new();
    headers.insert(
        "content-type".to_owned(),
        "application/json; charset=utf-8".to_owned(),
    );
    ApiResult {
        status,
        headers,
        body: serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec()),
    }
}

fn api_resp_to_result(res: ApiResponse, is_head: bool) -> ApiResult {
    ApiResult {
        status: res.status,
        headers: res.headers,
        body: if is_head { Vec::new() } else { res.body },
    }
}

fn core_err_response(e: CoreError) -> ApiResult {
    if is_busy_error(&e) {
        return out_json(503, &json!({ "error": BUSY_MESSAGE }));
    }
    match e {
        CoreError::Http {
            status,
            code: Some(code),
            message,
        } => out_json(status, &json!({ "error": message, "code": code })),
        CoreError::Http {
            status,
            code: None,
            message,
        } => out_json(status, &json!({ "error": message })),
        CoreError::InvalidInput(msg) => out_json(400, &json!({ "error": msg })),
        CoreError::Unsupported(msg) => out_json(501, &json!({ "error": msg })),
        other => out_json(500, &json!({ "error": other.to_string() })),
    }
}

pub trait DbSource {
    fn get_db(&mut self) -> Result<&RusqliteBackend, String>;
}

impl DbSource for &RusqliteBackend {
    fn get_db(&mut self) -> Result<&RusqliteBackend, String> {
        Ok(*self)
    }
}

pub fn forward_api(
    db_src: &mut dyn DbSource,
    call: ApiCall,
    on_extract: Option<&mut dyn FnMut(&RusqliteBackend, &str)>,
) -> ApiResult {
    let method = call.http.to_ascii_uppercase();
    let route = match resolve_api(&method, Some(&call.path)) {
        Ok(r) => r,
        Err(refusal) => {
            let bare_path = call.path.split('?').next().unwrap_or(&call.path);
            return out_json(
                refusal.status,
                &json!({ "error": refusal.error, "method": method, "path": bare_path }),
            );
        }
    };

    let mut req_headers = BTreeMap::new();
    let mut req_body: Option<Vec<u8>> = None;
    if method != "GET" && method != "HEAD" && route.rule.body != BodyKind::None
        && let Some(raw_bytes) = call.body.as_deref()
    {
        let declared = header_ci(&call.headers, "content-type");
        match check_body(route.rule, raw_bytes, declared) {
            Err(refusal) => {
                return out_json(
                    refusal.status,
                    &json!({ "error": refusal.error, "method": method, "path": route.canonical_path }),
                );
            }
            Ok(Some(checked)) => {
                req_headers.insert("content-type".to_owned(), checked.content_type);
                req_body = Some(checked.bytes);
            }
            Ok(None) => {}
        }
    }

    if (method == "GET" || method == "HEAD")
        && let Some(range) = header_ci(&call.headers, "range")
    {
        req_headers.insert("range".to_owned(), range.to_owned());
    }
    if method == "GET" || method == "HEAD" {
        for name in ["if-none-match", "accept-encoding"] {
            if let Some(v) = header_ci(&call.headers, name) {
                req_headers.insert(name.to_owned(), v.to_owned());
            }
        }
    }

    let db = match db_src.get_db() {
        Ok(d) => d,
        Err(msg) => return out_json(500, &json!({ "error": msg })),
    };

    let req = ApiRequest {
        method: method.clone(),
        path: route.canonical_path.clone(),
        query: route.query.clone(),
        headers: req_headers,
        body: req_body,
    };

    match dispatch_api_inner(db, &req, on_extract) {
        Ok(Some(res)) => api_resp_to_result(res, method == "HEAD"),
        Ok(None) => out_json(404, &json!({ "error": "not found" })),
        Err(e) => core_err_response(e),
    }
}

fn read_json_value(req: &ApiRequest) -> CoreResult<Value> {
    let bytes = req
        .body
        .as_deref()
        .ok_or_else(|| CoreError::http(400, "invalid JSON body"))?;
    serde_json::from_slice(bytes).map_err(|_| CoreError::http(400, "invalid JSON body"))
}

fn read_json_object(req: &ApiRequest) -> CoreResult<Map<String, Value>> {
    match read_json_value(req)? {
        Value::Object(m) => Ok(m),
        _ => Err(CoreError::http(400, "body must be an object")),
    }
}

fn string_array(v: Option<&Value>, name: &str) -> CoreResult<Vec<String>> {
    let Some(Value::Array(arr)) = v else {
        return Err(CoreError::http(400, format!("{name} must be an array of strings")));
    };
    let mut out = Vec::with_capacity(arr.len());
    for x in arr {
        let Some(s) = x.as_str() else {
            return Err(CoreError::http(400, format!("{name} must be an array of strings")));
        };
        out.push(s.to_owned());
    }
    Ok(out)
}

fn opt_str_param(req: &ApiRequest, key: &str) -> Option<String> {
    req.query
        .get(key)
        .filter(|s| !s.is_empty())
        .cloned()
}

fn int_param(req: &ApiRequest, key: &str) -> CoreResult<Option<i64>> {
    let Some(raw) = req.query.get(key).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<i64>()
        .map(Some)
        .map_err(|_| CoreError::http(400, format!("invalid number: {raw}")))
}

fn csv_param(req: &ApiRequest, key: &str) -> Vec<String> {
    req.query
        .get(key)
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn lib_param(db: &dyn SqlBackend, req: &ApiRequest) -> CoreResult<Option<i64>> {
    match req.query.get("library") {
        None => Ok(None),
        Some(v) => resolve_library_str(db, Some(v.as_str())).map(Some),
    }
}

fn json_ok(status: u16, body: &impl Serialize) -> CoreResult<Option<ApiResponse>> {
    let bytes = serde_json::to_vec(body)?;
    let mut headers = BTreeMap::new();
    headers.insert(
        "content-type".to_owned(),
        "application/json; charset=utf-8".to_owned(),
    );
    Ok(Some(ApiResponse {
        status,
        headers,
        body: bytes,
    }))
}

fn build_list_options(db: &dyn SqlBackend, req: &ApiRequest, include_limits: bool) -> CoreResult<ListOptions> {
    let extra_filter = if let Some(sk) = opt_str_param(req, "search") {
        ensure_search_schema(db)?;
        let saved = get_saved_search(db, &sk)?
            .ok_or_else(|| CoreError::http(404, "saved search not found"))?;
        let def = SearchDefinition {
            conditions: saved.conditions,
            options: saved.options,
        };
        let compiled = compile_search_now(db, &def)?;
        Some(ExtraFilter {
            sql: compiled.sql,
            params: compiled.params,
            include_trash: compiled.include_trash,
        })
    } else {
        None
    };

    Ok(ListOptions {
        library: lib_param(db, req)?,
        collection: opt_str_param(req, "collection"),
        tag: opt_str_param(req, "tag"),
        tags: None,
        q: opt_str_param(req, "q"),
        sort: opt_str_param(req, "sort"),
        dir: opt_str_param(req, "dir"),
        then: opt_str_param(req, "then"),
        limit: if include_limits { int_param(req, "limit")? } else { None },
        offset: if include_limits { int_param(req, "offset")? } else { None },
        unfiled: req.query.get("unfiled").map(String::as_str) == Some("1"),
        publications: req.query.get("publications").map(String::as_str) == Some("1"),
        trash: req.query.get("trash").map(String::as_str) == Some("1"),
        fields: if include_limits { csv_param(req, "fields") } else { Vec::new() },
        include: if include_limits { csv_param(req, "include") } else { Vec::new() },
        qmode: opt_str_param(req, "qmode"),
        extra_filter,
    })
}

/// One cached `GET /api/browser/db` export: the raw SQLite image of a library state, plus its
/// gzip form once a client has asked for it.
struct SnapshotCacheEntry {
    db_path: String,
    state: String,
    raw: Arc<Vec<u8>>,
    gz: Option<Arc<Vec<u8>>>,
}

/// Most recent snapshots, at most one per library file (snapshots run to tens of MiB).
static SNAPSHOT_CACHE: Mutex<Vec<SnapshotCacheEntry>> = Mutex::new(Vec::new());
/// Serializes exports so concurrent first requests for one state export it once.
static SNAPSHOT_BUILD: Mutex<()> = Mutex::new(());
const SNAPSHOT_CACHE_MAX: usize = 4;

fn lock_ignoring_poison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// FNV-1a over the length and mtime of the library file and its `-wal`: catches commits that the
/// change log does not record (tag colours, view state) at the cost of two `stat` calls.
fn library_file_stamp(db_path: &str) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for b in bytes {
            h ^= u64::from(*b);
            h = h.wrapping_mul(PRIME);
        }
    };
    for path in [db_path.to_owned(), format!("{db_path}-wal")] {
        if let Ok(meta) = std::fs::metadata(&path) {
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            mix(&meta.len().to_le_bytes());
            mix(&mtime_ns.to_le_bytes());
        }
        mix(&[0xff]);
    }
    h
}

/// A cheap fingerprint of the library's current state, or `None` when it cannot be read (the
/// snapshot is then exported without an ETag and without caching).
fn snapshot_state(db: &RusqliteBackend) -> Option<String> {
    let rows = db
        .query_rows(
            "SELECT (SELECT COALESCE(MAX(seq), 0) FROM change_log) AS seq, \
             (SELECT COUNT(*) FROM items) AS items, \
             (SELECT COUNT(*) FROM collections) AS collections, \
             (SELECT COUNT(*) FROM attachments) AS attachments",
            &[],
        )
        .ok()?;
    let row = rows.first()?;
    let seq = row.get_i64("seq")?;
    let items = row.get_i64("items")?;
    let collections = row.get_i64("collections")?;
    let attachments = row.get_i64("attachments")?;
    let stamp = if db.path() == ":memory:" {
        0
    } else {
        library_file_stamp(db.path())
    };
    Some(format!(
        "seq-{seq}-n-{items}-{collections}-{attachments}-f{stamp:x}"
    ))
}

/// `Accept-Encoding` accepts gzip when it lists `gzip` (or `x-gzip`) without `q=0`.
fn accepts_gzip(accept_encoding: &str) -> bool {
    accept_encoding.split(',').any(|part| {
        let mut pieces = part.split(';');
        let name = pieces.next().unwrap_or("").trim();
        if !(name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip")) {
            return false;
        }
        !pieces.any(|p| {
            p.trim()
                .strip_prefix("q=")
                .and_then(|q| q.trim().parse::<f32>().ok())
                .is_some_and(|q| q <= 0.0)
        })
    })
}

/// `If-None-Match` matches `etag` (weak comparison; `*` matches any current representation).
fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    let bare = |s: &str| s.trim().trim_start_matches("W/").to_owned();
    let want = bare(etag);
    if_none_match
        .split(',')
        .any(|candidate| candidate.trim() == "*" || bare(candidate) == want)
}

fn snapshot_cache_get(db_path: &str, state: &str, raw_mode: bool) -> Option<Arc<Vec<u8>>> {
    let cache = lock_ignoring_poison(&SNAPSHOT_CACHE);
    let entry = cache
        .iter()
        .find(|e| e.db_path == db_path && e.state == state)?;
    if raw_mode {
        Some(Arc::clone(&entry.raw))
    } else {
        entry.gz.as_ref().map(Arc::clone)
    }
}

fn snapshot_cache_put(
    db_path: &str,
    state: &str,
    raw: Arc<Vec<u8>>,
    gz: Option<Arc<Vec<u8>>>,
) {
    let mut cache = lock_ignoring_poison(&SNAPSHOT_CACHE);
    cache.retain(|e| e.db_path != db_path);
    if cache.len() >= SNAPSHOT_CACHE_MAX {
        cache.remove(0);
    }
    cache.push(SnapshotCacheEntry {
        db_path: db_path.to_owned(),
        state: state.to_owned(),
        raw,
        gz,
    });
}

/// The snapshot bytes for the library's current `state`, from memory when this state was already
/// exported.
fn snapshot_bytes(
    db: &RusqliteBackend,
    state: Option<&str>,
    raw_mode: bool,
) -> CoreResult<(Arc<Vec<u8>>, Option<String>)> {
    // In-memory libraries share one path string, so they are never cached.
    let cache_state = state.filter(|_| db.path() != ":memory:");
    let Some(state) = cache_state else {
        let raw = RusqliteBackend::export_metadata_snapshot(db)?;
        let body = Arc::new(if raw_mode {
            raw
        } else {
            zn_core::gzip_fast(&raw)?
        });
        return Ok((body, snapshot_state(db)));
    };
    let path = db.path();
    if let Some(hit) = snapshot_cache_get(path, state, raw_mode) {
        return Ok((hit, Some(state.to_owned())));
    }

    let _build = lock_ignoring_poison(&SNAPSHOT_BUILD);
    if let Some(hit) = snapshot_cache_get(path, state, raw_mode) {
        return Ok((hit, Some(state.to_owned())));
    }
    let cached_raw = {
        let cache = lock_ignoring_poison(&SNAPSHOT_CACHE);
        cache
            .iter()
            .find(|e| e.db_path == path && e.state == state)
            .map(|e| Arc::clone(&e.raw))
    };
    let (raw, final_state) = match cached_raw {
        Some(raw) => (raw, state.to_owned()),
        None => {
            let exported = Arc::new(RusqliteBackend::export_metadata_snapshot(db)?);
            // Exporting may lazily backfill `item_ident` into `-wal`; recompute the state stamp
            // afterwards so the cached entry and returned ETag match the very next 304 check.
            let post_state = snapshot_state(db).unwrap_or_else(|| state.to_owned());
            (exported, post_state)
        }
    };
    if raw_mode {
        snapshot_cache_put(path, &final_state, Arc::clone(&raw), None);
        return Ok((raw, Some(final_state)));
    }
    let gz = Arc::new(zn_core::gzip_fast(&raw)?);
    snapshot_cache_put(path, &final_state, raw, Some(Arc::clone(&gz)));
    Ok((gz, Some(final_state)))
}

/// `GET /api/browser/db`: the metadata-only SQLite image for the browser's Open Library.
///
/// Gzip by default (`application/x-sqlite3+gzip`); the plain image (`application/vnd.sqlite3`)
/// when `?raw=1` or when `Accept-Encoding` is sent without gzip (loopback skips ~200 ms of
/// compress + decompress). The response carries a weak `ETag` built from the change-log head and
/// the table counts; a matching `If-None-Match` answers `304` without exporting anything.
fn handle_browser_db(db: &RusqliteBackend, req: &ApiRequest) -> CoreResult<ApiResponse> {
    let raw_mode = req
        .query
        .get("raw")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        || header_ci(&req.headers, "accept-encoding").is_some_and(|v| !accepts_gzip(v));

    let state = snapshot_state(db);
    let etag_for = |s: &str| format!("W/\"{s}-{}\"", if raw_mode { "raw" } else { "gz" });
    let etag = state.as_deref().map(etag_for);

    let mut headers = BTreeMap::new();
    headers.insert("cache-control".to_owned(), "no-cache".to_owned());
    headers.insert("vary".to_owned(), "Accept-Encoding".to_owned());
    if let Some(tag) = &etag {
        headers.insert("etag".to_owned(), tag.clone());
        if header_ci(&req.headers, "if-none-match").is_some_and(|inm| etag_matches(inm, tag)) {
            return Ok(ApiResponse {
                status: 304,
                headers,
                body: Vec::new(),
            });
        }
    }

    let (body, post_state) = snapshot_bytes(db, state.as_deref(), raw_mode)?;
    if let Some(s) = post_state.as_deref() {
        headers.insert("etag".to_owned(), etag_for(s));
    }
    let (content_type, marker) = if raw_mode {
        ("application/vnd.sqlite3", "metadata-raw")
    } else {
        ("application/x-sqlite3+gzip", "metadata-gzip")
    };
    headers.insert("content-type".to_owned(), content_type.to_owned());
    headers.insert("x-zinc-snapshot".to_owned(), marker.to_owned());
    Ok(ApiResponse {
        status: 200,
        headers,
        body: body.as_slice().to_vec(),
    })
}

/// Library API routes over a library, answering with the network switched off (the browser host).
fn dispatch_api_inner(
    db: &RusqliteBackend,
    req: &ApiRequest,
    on_extract: Option<&mut dyn FnMut(&RusqliteBackend, &str)>,
) -> CoreResult<Option<ApiResponse>> {
    dispatch_api_with_http(db, req, on_extract, &DisabledHttpBackend)
}

/// Library API routes (`/api/items`, `/api/collections`, `/api/searches`, `/api/maintenance/*`, `/api/add/*`,
/// `/api/io/*`, ...) with the caller's outbound HTTP. `Ok(None)` for paths this does not serve.
pub fn dispatch_api_with_http(
    db: &RusqliteBackend,
    req: &ApiRequest,
    on_extract: Option<&mut dyn FnMut(&RusqliteBackend, &str)>,
    http: &dyn zn_core::traits::HttpBackend,
) -> CoreResult<Option<ApiResponse>> {
    let path = req.path.as_str();
    let method = req.method.as_str();
    let db_file = (db.path() != ":memory:").then(|| db.path());

    // Feature prefixes
    if path.starts_with("/api/ui/") {
        return Ok(handle_ui_api(db, global_state(), req));
    }

    if path.starts_with("/api/add/") {
        let env = AddFileEnv::native(db_file);
        let net = NetOptions::default();
        let mut ext_key: Option<String> = None;
        let resp = if on_extract.is_some() {
            let mut capture = |_: &dyn SqlBackend, key: &str| -> CoreResult<()> {
                ext_key = Some(key.to_owned());
                Ok(())
            };
            handle_add_items_api(
                db,
                http,
                &NativeFs,
                req,
                &env,
                &net,
                Some(&mut capture),
            )
        } else {
            handle_add_items_api(db, http, &NativeFs, req, &env, &net, None)
        };
        if let (Some(cb), Some(key)) = (on_extract, ext_key) {
            cb(db, &key);
        }
        return Ok(resp);
    }

    if path.starts_with("/api/references/") {
        let mut opts = ResolveOptions {
            refresh: false,
            mailto: None,
            now_ms: Some(now_ms()),
            base_dir: db_file.and_then(|f| {
                let cfg = read_config(Some(f));
                let zb = configured_zotero_data_dir(f, None);
                effective_base_dir(&cfg, zb.as_deref())
            }),
            net: NetOptions::default(),
        };
        let _ = &mut opts;
        return Ok(handle_references_api(
            db,
            http,
            Some(&NativeFs),
            req,
            &opts,
            ReferencesHooks::default(),
        ));
    }

    if path.starts_with("/api/fulltext/") {
        let data_dir = db_file
            .and_then(|f| Path::new(f).parent())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".".to_owned());
        let mut svc = FulltextService::new(&NativeFs, data_dir, db_file.map(str::to_owned), None, None, None);
        let clock = SystemClock;
        let ctx = FulltextApiCtx {
            db,
            fs: &NativeFs,
            http: Some(http),
            clock: &clock,
            bridge: None,
            open_external: None,
        };
        return Ok(handle_fulltext_api(req, &mut svc, &ctx));
    }

    if path == "/api/duplicates" || path.starts_with("/api/duplicates/") {
        return handle_duplicates(db, req);
    }

    if path.starts_with("/api/maintenance/") {
        return handle_maintenance(db, db_file, req);
    }

    if path == "/api/searches" || path.starts_with("/api/searches/") {
        return handle_searches(db, req);
    }

    if path.starts_with("/api/io/") {
        return handle_io(db, db_file, req);
    }

    if path.starts_with("/api/bbt/") {
        return handle_bbt(db, req);
    }

    if path == "/api/browser/db" {
        if method != "GET" {
            return Err(CoreError::http(405, "method not allowed"));
        }
        return handle_browser_db(db, req).map(Some);
    }

    if path == "/api/translators/status" {
        if method != "GET" {
            return Err(CoreError::http(405, "method not allowed"));
        }
        let (translator_count, web_translator_count) = match crate::translators::dir_for(db_file) {
            Some((dir, _)) => {
                let entries = crate::translators::list_translators(&dir);
                let web = entries
                    .iter()
                    .filter(|e| {
                        e.meta
                            .get("translatorType")
                            .and_then(Value::as_u64)
                            .is_some_and(|t| (t & 4) != 0)
                    })
                    .count();
                (entries.len(), web)
            }
            None => (0, 0),
        };
        return json_ok(
            200,
            &json!({
                "installed": translator_count > 0,
                "translatorCount": translator_count,
                "webTranslatorCount": web_translator_count,
                "syncBusy": false,
                "autoDownloadEnabled": false,
                "preferSiteTranslators": false,
            }),
        );
    }

    if path == "/api/translators/sync" {
        if method != "POST" {
            return Err(CoreError::http(405, "method not allowed"));
        }
        return json_ok(501, &json!({ "error": "this route requires the desktop app" }));
    }

    if path.starts_with("/api/translate/") || path.starts_with("/api/cite/") {
        return json_ok(501, &json!({ "error": "this route requires the desktop app" }));
    }

    // Core routes
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).skip(1).collect();
    match parts.as_slice() {
        ["libraries"] => {
            if method != "GET" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let libs = list_libraries(db, false)?;
            let mut out = Vec::with_capacity(libs.len());
            for l in libs {
                let pending = pending_count(db, l.id)?;
                let mut v = serde_json::to_value(&l)?;
                if let Value::Object(ref mut m) = v {
                    m.insert("pending".into(), Value::from(pending));
                }
                out.push(v);
            }
            json_ok(200, &json!({ "libraries": out }))
        }
        ["schema"] => {
            if method != "GET" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            json_ok(200, get_schema())
        }
        ["tags"] => {
            if method != "GET" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let lib = lib_param(db, req)?.unwrap_or(USER_LIBRARY);
            json_ok(200, &list_tags(db, lib)?)
        }
        ["tag-colors"] => match method {
            "GET" => json_ok(200, &get_tag_colors(db)?),
            "PUT" => {
                let body = read_json_value(req)?;
                json_ok(200, &set_tag_colors(db, &body)?)
            }
            _ => Err(CoreError::http(405, "method not allowed")),
        },
        ["search"] => {
            if method != "GET" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let q = req.query.get("q").map(String::as_str).unwrap_or("");
            let res = search_items(
                db,
                q,
                SearchOpts {
                    limit: int_param(req, "limit")?,
                    offset: int_param(req, "offset")?,
                    library: lib_param(db, req)?,
                },
            )?;
            json_ok(200, &res)
        }
        ["collections"] => match method {
            "GET" => {
                let lib = lib_param(db, req)?.unwrap_or(USER_LIBRARY);
                json_ok(200, &list_collections(db, lib)?)
            }
            "POST" => {
                let b = read_json_object(req)?;
                let name = b.get("name").and_then(Value::as_str).unwrap_or("");
                let parent_key = b.get("parentKey").and_then(Value::as_str);
                let lib = match b.get("library") {
                    Some(v) => Some(resolve_library(db, Some(v))?),
                    None => None,
                };
                let c = create_collection(db, name, parent_key, lib, CreateCollectionOptions::default())?;
                json_ok(201, &c)
            }
            _ => Err(CoreError::http(405, "method not allowed")),
        },
        ["collections", key] => match method {
            "PATCH" => {
                let b = read_json_value(req)?;
                json_ok(200, &update_collection_value(db, key, &b)?)
            }
            "DELETE" => {
                delete_collection(db, key)?;
                json_ok(200, &json!({ "ok": true }))
            }
            _ => Err(CoreError::http(405, "method not allowed")),
        },
        ["collections", key, "items"] => {
            if method != "POST" && method != "DELETE" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let b = read_json_object(req)?;
            let keys = string_array(b.get("keys"), "keys")?;
            if method == "POST" {
                add_items_to_collection(db, key, &keys)?;
            } else {
                remove_items_from_collection(db, key, &keys)?;
            }
            json_ok(200, &json!({ "ok": true }))
        }
        ["items"] => match method {
            "GET" => {
                let opts = build_list_options(db, req, true)?;
                json_ok(200, &list_items(db, &opts)?)
            }
            "POST" => {
                let b = read_json_object(req)?;
                let Some(Value::Object(data)) = b.get("data") else {
                    return Err(CoreError::http(400, "data is required"));
                };
                let lib = match b.get("library") {
                    Some(v) => Some(resolve_library(db, Some(v))?),
                    None => None,
                };
                let detail = create_item(db, data, lib, CreateItemOptions::default())?;
                if let Some(k) = detail.data.get("key").and_then(Value::as_str) {
                    index_item(db, k)?;
                }
                json_ok(201, &detail)
            }
            _ => Err(CoreError::http(405, "method not allowed")),
        },
        ["items", "groups"] => {
            if method != "GET" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let by = req.query.get("by").map(String::as_str).unwrap_or("");
            let dir = opt_str_param(req, "dir");
            let opts = build_list_options(db, req, false)?;
            json_ok(200, &list_item_groups(db, by, dir.as_deref(), &opts)?)
        }
        ["items", "index"] => {
            if method != "GET" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let key = req
                .query
                .get("key")
                .filter(|k| is_valid_key_seg(k))
                .ok_or_else(|| CoreError::http(400, "key is required"))?;
            let opts = build_list_options(db, req, false)?;
            json_ok(200, &json!({ "index": item_index(db, key, &opts)? }))
        }
        ["items", "lookup"] => {
            if method != "GET" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let url = opt_str_param(req, "url");
            let canonical_url = opt_str_param(req, "canonicalUrl");
            let doi = opt_str_param(req, "doi");
            let pmid = opt_str_param(req, "pmid");
            let arxiv = opt_str_param(req, "arxiv");
            if url.is_none()
                && canonical_url.is_none()
                && doi.is_none()
                && pmid.is_none()
                && arxiv.is_none()
            {
                return Err(CoreError::http(400, "url, doi, pmid, or arxiv is required"));
            }
            let library_id = lib_param(db, req)?;
            let mut item = lookup_existing_item(
                db,
                &LookupItemQuery {
                    url: url.as_deref().or(canonical_url.as_deref()),
                    doi: doi.as_deref(),
                    pmid: pmid.as_deref(),
                    arxiv: arxiv.as_deref(),
                    library_id,
                },
            )?;
            if item.is_none()
                && url.is_some()
                && let Some(canon) = canonical_url.as_deref()
                && url.as_deref() != Some(canon)
            {
                item = lookup_existing_item(
                    db,
                    &LookupItemQuery {
                        url: Some(canon),
                        doi: None,
                        pmid: None,
                        arxiv: None,
                        library_id,
                    },
                )?;
            }
            json_ok(200, &json!({ "found": item.is_some(), "item": item }))
        }
        ["items", key] => match method {
            "GET" => {
                let detail = get_item_detail(db, key)?
                    .ok_or_else(|| CoreError::http(404, "item not found"))?;
                json_ok(200, &detail)
            }
            "PATCH" => {
                let b = read_json_object(req)?;
                let Some(Value::Object(data)) = b.get("data") else {
                    return Err(CoreError::http(400, "data is required"));
                };
                let detail = patch_item(db, key, data)?;
                index_item(db, key)?;
                json_ok(200, &detail)
            }
            _ => Err(CoreError::http(405, "method not allowed")),
        },
        ["items", key, "duplicate"] => {
            if method != "POST" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let env = AddFileEnv::native(db_file);
            let detail = duplicate_item_with_fs(db, &NativeFs, key, &env)?;
            json_ok(201, &detail)
        }
        ["items", key, "tags"] => {
            if method != "POST" && method != "DELETE" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let b = read_json_object(req)?;
            let tags = string_array(b.get("tags"), "tags")?;
            if method == "POST" {
                add_tags(db, key, &tags)?;
            } else {
                remove_tags(db, key, &tags)?;
            }
            index_item(db, key)?;
            json_ok(200, &json!({ "ok": true }))
        }
        ["items", key, "related"] => {
            if method != "POST" && method != "DELETE" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let b = read_json_object(req)?;
            let keys = string_array(b.get("keys"), "keys")?;
            let detail = if method == "POST" {
                add_related(db, key, &keys)?
            } else {
                remove_related(db, key, &keys)?
            };
            json_ok(200, &detail)
        }
        ["attachments", key, "file"] => match method {
            "GET" | "HEAD" => Ok(Some(serve_attachment_file(db, db_file, req, key)?)),
            "PUT" => {
                let text = std::str::from_utf8(req.body.as_deref().unwrap_or(&[]))
                    .map_err(|_| CoreError::http(400, "the body must be JSON {dataBase64}"))?;
                let (bytes, deleted_pages) = parse_replace_json_body(text)?;
                let res = replace_attachment_file_bytes(
                    db,
                    db_file,
                    None,
                    key,
                    &bytes,
                    &deleted_pages,
                    ReplaceHooks::default(),
                )?;
                json_ok(200, &res)
            }
            _ => Err(CoreError::http(405, "method not allowed")),
        },
        ["attachments", key, "annotations"] => match method {
            "GET" => json_ok(200, &get_annotations(db, key)?),
            "PUT" => {
                let body = read_json_value(req)?;
                upsert_annotations_value(db, key, &body)?;
                json_ok(200, &json!({ "ok": true }))
            }
            "DELETE" => {
                let b = read_json_object(req)?;
                let ids = string_array(b.get("ids"), "ids")?;
                delete_annotations(db, key, &ids)?;
                json_ok(200, &json!({ "ok": true }))
            }
            _ => Err(CoreError::http(405, "method not allowed")),
        },
        ["attachments", key, "view-state"] => match method {
            "GET" => json_ok(200, &get_view_state(db, key)?),
            "PUT" => {
                let body = read_json_value(req)?;
                if !body.is_object() {
                    return Err(CoreError::http(400, "body must be an object"));
                }
                put_view_state(db, key, &body)?;
                json_ok(200, &json!({ "ok": true }))
            }
            _ => Err(CoreError::http(405, "method not allowed")),
        },
        _ => Ok(None),
    }
}

fn parse_byte_range(range_hdr: &str, size: u64) -> Option<(u64, u64, bool)> {
    let trimmed = range_hdr.trim();
    let rest = trimmed.strip_prefix("bytes=")?;
    let (start_s, end_s) = rest.split_once('-')?;
    if start_s.is_empty() && end_s.is_empty() {
        return None;
    }
    if !start_s.bytes().all(|b| b.is_ascii_digit()) || !end_s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if size == 0 || suffix == 0 {
            return Some((0, 0, true));
        }
        let start = size.saturating_sub(suffix);
        return Some((start, size - 1, false));
    }
    let start: u64 = start_s.parse().ok()?;
    let end: u64 = if end_s.is_empty() {
        size.saturating_sub(1)
    } else {
        end_s.parse::<u64>().ok()?.min(size.saturating_sub(1))
    };
    if size == 0 || start >= size || start > end {
        return Some((0, 0, true));
    }
    Some((start, end, false))
}

fn read_file_range(path: &str, start: u64, len: usize) -> CoreResult<Vec<u8>> {
    let mut file = File::open(path).map_err(|e| {
        let onedrive = if path.to_ascii_lowercase().contains("onedrive") {
            " (OneDrive could not download it; check OneDrive is signed in and online, or mark the folder 'Always keep on this device')"
        } else {
            ""
        };
        CoreError::http(503, format!("The file could not be read{onedrive}: {e}"))
    })?;
    if start > 0 {
        file.seek(SeekFrom::Start(start)).map_err(|e| {
            CoreError::http(503, format!("The file could not be read: {e}"))
        })?;
    }
    let mut buf = vec![0u8; len];
    let mut filled = 0;
    while filled < len {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(CoreError::http(
                    503,
                    format!("The file could not be read: {e}"),
                ))
            }
        }
    }
    buf.truncate(filled);
    Ok(buf)
}

fn serve_attachment_file(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    req: &ApiRequest,
    key: &str,
) -> CoreResult<ApiResponse> {
    let base_dir = db_file.and_then(|f| {
        let cfg = read_config(Some(f));
        let zb = configured_zotero_data_dir(f, None);
        effective_base_dir(&cfg, zb.as_deref())
    });
    let att = get_attachment_with_base(db, key, base_dir.as_deref())?
        .ok_or_else(|| CoreError::http(404, "attachment not found"))?;
    let path = att
        .path
        .filter(|p| !p.is_empty())
        .ok_or_else(|| CoreError::http(404, "file not found on disk"))?;
    let meta = std::fs::metadata(&path)
        .ok()
        .filter(|m| m.is_file())
        .ok_or_else(|| CoreError::http(404, "file not found on disk"))?;
    let size = meta.len();

    let content_type = att
        .content_type
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| guess_content_type(&path));

    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_owned(), content_type);
    headers.insert("accept-ranges".to_owned(), "bytes".to_owned());
    headers.insert("cache-control".to_owned(), "no-cache".to_owned());

    let is_head = req.method == "HEAD";
    if let Some(range) = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("range"))
        .map(|(_, v)| v.as_str())
        && let Some((start, end, unsatisfiable)) = parse_byte_range(range, size)
    {
        if unsatisfiable {
            headers.insert("content-range".to_owned(), format!("bytes */{size}"));
            return Ok(ApiResponse {
                status: 416,
                headers,
                body: Vec::new(),
            });
        }
        let len = (end - start + 1) as usize;
        headers.insert("content-range".to_owned(), format!("bytes {start}-{end}/{size}"));
        headers.insert("content-length".to_owned(), len.to_string());
        let body = if is_head {
            Vec::new()
        } else {
            read_file_range(&path, start, len)?
        };
        return Ok(ApiResponse {
            status: 206,
            headers,
            body,
        });
    }

    headers.insert("content-length".to_owned(), size.to_string());
    let body = if is_head || size == 0 {
        Vec::new()
    } else {
        read_file_range(&path, 0, size as usize)?
    };
    Ok(ApiResponse {
        status: 200,
        headers,
        body,
    })
}

fn handle_duplicates(db: &dyn SqlBackend, req: &ApiRequest) -> CoreResult<Option<ApiResponse>> {
    ensure_duplicates_schema(db)?;
    let tail = req
        .path
        .strip_prefix("/api/duplicates")
        .unwrap_or("")
        .trim_start_matches('/');
    let method = req.method.as_str();

    if tail.is_empty() {
        if method != "GET" {
            return Err(CoreError::http(405, "method not allowed"));
        }
        let include_summary = req.query.get("summary").map(String::as_str) == Some("1");
        let library = lib_param(db, req)?;
        return json_ok(
            200,
            &detect_duplicates(
                db,
                DetectOptions {
                    include_summary,
                    library,
                },
            )?,
        );
    }

    match tail {
        "set" => {
            if method != "GET" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let keys = csv_param(req, "keys");
            json_ok(200, &get_duplicate_set_details(db, &keys)?)
        }
        "merge" => {
            if method != "POST" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let input: MergeDuplicatesInput = serde_json::from_value(Value::Object(read_json_object(req)?))
                .map_err(|e| CoreError::http(400, e.to_string()))?;
            json_ok(200, &merge_duplicate_items(db, input)?)
        }
        "not-duplicates" => {
            if method != "POST" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let b = read_json_object(req)?;
            let keys = string_array(b.get("keys"), "keys")?;
            mark_not_duplicates(db, &keys)?;
            json_ok(200, &json!({ "ok": true }))
        }
        _ => Ok(None),
    }
}

fn parse_days(v: Option<&Value>) -> CoreResult<Option<f64>> {
    let Some(val) = v else {
        return Ok(None);
    };
    match val {
        Value::Null => Ok(None),
        Value::String(s) if s.is_empty() => Ok(None),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(-1.0);
            if !f.is_finite() || f < 0.0 {
                return Err(CoreError::http(400, "olderThanDays must be a non-negative number"));
            }
            Ok(Some(f))
        }
        Value::String(s) => {
            let f: f64 = s
                .parse()
                .map_err(|_| CoreError::http(400, "olderThanDays must be a non-negative number"))?;
            if !f.is_finite() || f < 0.0 {
                return Err(CoreError::http(400, "olderThanDays must be a non-negative number"));
            }
            Ok(Some(f))
        }
        _ => Err(CoreError::http(400, "olderThanDays must be a non-negative number")),
    }
}

fn handle_maintenance(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    req: &ApiRequest,
) -> CoreResult<Option<ApiResponse>> {
    let route = req
        .path
        .strip_prefix("/api/maintenance/")
        .unwrap_or("")
        .trim_end_matches('/');
    let method = req.method.as_str();
    let storage_dir = own_storage_dir(db_file);

    match (method, route) {
        ("GET", "trash") => {
            let days_val = req.query.get("olderThanDays").map(|s| Value::String(s.clone()));
            let days = parse_days(days_val.as_ref())?;
            let lib = lib_param(db, req)?.unwrap_or(USER_LIBRARY);
            json_ok(200, &trash_counts(db, days, lib, now_ms())?)
        }
        ("GET", "tags/automatic") => {
            let lib = lib_param(db, req)?.unwrap_or(USER_LIBRARY);
            json_ok(200, &automatic_tags(db, lib)?)
        }
        ("POST", "empty-trash") => {
            let b = read_json_object(req)?;
            let days = parse_days(b.get("olderThanDays"))?;
            let lib = resolve_library(db, b.get("library"))?;
            let keys = trashed_keys(db, days, lib, now_ms())?;
            json_ok(200, &erase_items(db, &keys, storage_dir.as_deref())?)
        }
        ("POST", "erase") => {
            let b = read_json_object(req)?;
            let keys = string_array(b.get("keys"), "keys")?;
            json_ok(200, &erase_items(db, &keys, storage_dir.as_deref())?)
        }
        ("POST", "erase/preview") => {
            let b = read_json_object(req)?;
            let keys = string_array(b.get("keys"), "keys")?;
            let total = with_descendants(db, &keys)?.len();
            json_ok(200, &json!({ "items": keys.len(), "total": total }))
        }
        ("POST", "tags/rename") => {
            let b = read_json_object(req)?;
            let from = b.get("from").and_then(Value::as_str).unwrap_or("");
            let to = b.get("to").and_then(Value::as_str).unwrap_or("");
            let lib = resolve_library(db, b.get("library"))?;
            json_ok(200, &rename_tag(db, from, to, lib)?)
        }
        ("POST", "tags/delete") => {
            let b = read_json_object(req)?;
            let tags = string_array(b.get("tags"), "tags")?;
            let lib = resolve_library(db, b.get("library"))?;
            json_ok(200, &delete_tags(db, &tags, lib)?)
        }
        ("POST", "tags/delete-automatic") => {
            let b = read_json_object(req)?;
            let lib = resolve_library(db, b.get("library"))?;
            json_ok(200, &delete_automatic_tags(db, lib)?)
        }
        ("POST", "rename-files") => {
            let b = read_json_object(req)?;
            let keys = string_array(b.get("attachmentKeys"), "attachmentKeys")?;
            let results = rename_files(db, &keys, storage_dir.as_deref())?;
            json_ok(200, &json!({ "results": results }))
        }
        _ => Ok(None),
    }
}

fn handle_searches(db: &dyn SqlBackend, req: &ApiRequest) -> CoreResult<Option<ApiResponse>> {
    ensure_search_schema(db)?;
    let tail = req
        .path
        .strip_prefix("/api/searches")
        .unwrap_or("")
        .trim_start_matches('/');
    let method = req.method.as_str();
    let clock = SystemClock;

    if tail.is_empty() {
        return match method {
            "GET" => json_ok(200, &list_saved_searches(db)?),
            "POST" => {
                let b = read_json_value(req)?;
                if !b.is_object() {
                    return Err(CoreError::http(400, "body must be an object"));
                }
                json_ok(201, &create_saved_search(db, &b, &clock)?)
            }
            _ => Err(CoreError::http(405, "method not allowed")),
        };
    }

    if tail == "run" {
        if method != "POST" {
            return Err(CoreError::http(405, "method not allowed"));
        }
        let b_val = read_json_value(req)?;
        let Some(b) = b_val.as_object() else {
            return Err(CoreError::http(400, "body must be an object"));
        };
        let def = normalize_search(&b_val)?;
        let compiled = compile_search_now(db, &def)?;
        let str_list = |k: &str| -> Vec<String> {
            b.get(k)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let opts = ListOptions {
            sort: b.get("sort").and_then(Value::as_str).map(str::to_owned),
            dir: b.get("dir").and_then(Value::as_str).map(str::to_owned),
            then: b.get("then").and_then(Value::as_str).map(str::to_owned),
            limit: b.get("limit").and_then(Value::as_i64),
            offset: b.get("offset").and_then(Value::as_i64),
            fields: str_list("fields"),
            include: str_list("include"),
            extra_filter: Some(ExtraFilter {
                sql: compiled.sql,
                params: compiled.params,
                include_trash: compiled.include_trash,
            }),
            ..Default::default()
        };
        return json_ok(200, &list_items(db, &opts)?);
    }

    if !tail.contains('/') {
        return match method {
            "GET" => {
                let s = get_saved_search(db, tail)?
                    .ok_or_else(|| CoreError::http(404, "saved search not found"))?;
                json_ok(200, &s)
            }
            "PATCH" => {
                let b = read_json_value(req)?;
                if !b.is_object() {
                    return Err(CoreError::http(400, "body must be an object"));
                }
                json_ok(200, &update_saved_search(db, tail, &b, &clock)?)
            }
            "DELETE" => {
                delete_saved_search(db, tail)?;
                json_ok(200, &json!({ "ok": true }))
            }
            _ => Err(CoreError::http(405, "method not allowed")),
        };
    }

    Ok(None)
}

fn handle_io(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    req: &ApiRequest,
) -> CoreResult<Option<ApiResponse>> {
    let route = req
        .path
        .strip_prefix("/api/io/")
        .unwrap_or("")
        .trim_end_matches('/');
    if req.method != "POST" {
        return Err(CoreError::http(405, "method not allowed"));
    }
    let b = read_json_object(req)?;

    match route {
        "import" => {
            let text = b
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| CoreError::http(400, "text is required"))?;
            let format = match b.get("format") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => return Err(CoreError::http(400, "format must be a string")),
            };
            let collection_key = match b.get("collectionKey") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.is_empty() => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => return Err(CoreError::http(400, "collectionKey must be a string")),
            };
            let duplicate_policy = match b.get("duplicates") {
                None | Some(Value::Null) => ImportDuplicatePolicy::Skip,
                Some(Value::String(s)) if s == "skip" => ImportDuplicatePolicy::Skip,
                Some(Value::String(s)) if s == "import" => ImportDuplicatePolicy::Import,
                Some(_) => {
                    return Err(CoreError::http(400, "duplicates must be \"skip\" or \"import\""))
                }
            };
            // A missing or empty `collectionName` gives the dated default collection, a name
            // creates that collection, and `null` files the items without a collection.
            let collection_name = match b.get("collectionName") {
                Some(Value::Null) => Some(String::new()),
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
                _ => None,
            };

            // The request comes from a browser page: no `base_path`, so attachment files are
            // never read from disk and only link attachments are created.
            let request = ImportTextRequest {
                text: text.to_owned(),
                format,
                base_path: None,
                collection_key,
                library: None,
                collection_name,
                auto_tag: b.get("autoTag").and_then(Value::as_bool) != Some(false),
                auto_attach_pdfs: false,
                duplicate_policy,
            };
            let result = import_text_into_library(db, request)?;
            json_ok(200, &result)
        }
        "export" => {
            let format = b
                .get("format")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::http(400, "format is required"))?;
            let (label_ext, content_type) = match format {
                "bibtex" | "biblatex" => ("bib", "application/x-bibtex; charset=utf-8"),
                "ris" => ("ris", "application/x-research-info-systems; charset=utf-8"),
                "csljson" => ("json", "application/json; charset=utf-8"),
                "csv" => ("csv", "text/csv; charset=utf-8"),
                "rdf" => ("rdf", "application/rdf+xml; charset=utf-8"),
                "mods" => ("xml", "application/mods+xml; charset=utf-8"),
                "betterbibtex" | "betterbiblatex" => ("bib", "application/x-bibtex; charset=utf-8"),
                "bettercsljson" => ("json", "application/json; charset=utf-8"),
                "bettercslyaml" => ("yml", "application/x-yaml; charset=utf-8"),
                other => {
                    return Err(CoreError::http(
                        400,
                        format!(
                            "unknown format: {other} (use bibtex, biblatex, ris, csljson, csv, rdf or mods)"
                        ),
                    ))
                }
            };

            let req_keys: Option<Vec<String>> = match b.get("keys") {
                None | Some(Value::Null) => None,
                Some(v) => Some(string_array(Some(v), "keys")?),
            };
            let collection_key = b
                .get("collectionKey")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let include_notes = b.get("includeNotes").and_then(Value::as_bool).unwrap_or(false);
            let library = match b.get("library") {
                Some(v) if !v.is_null() => resolve_library(db, Some(v))?,
                _ => USER_LIBRARY,
            };

            let keys = select_export_keys(db, req_keys.as_deref(), collection_key, library)?;
            let mut gathered = gather_export_items(db, &keys, include_notes)?;

            let text = if let Some(bbt_fmt) = BbtExportFormat::from_str_name(format) {
                let bbt_items: Vec<BbtExportItem> = gathered
                    .iter()
                    .map(|g| BbtExportItem {
                        data: g["data"].clone(),
                        tags: g["tags"]
                            .as_array()
                            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                            .unwrap_or_default(),
                        note_html: include_notes.then(|| {
                            g["noteHtml"]
                                .as_array()
                                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                                .unwrap_or_default()
                        }),
                        files: None,
                    })
                    .collect();
                export_better_format(
                    db,
                    bbt_fmt,
                    &bbt_items,
                    &BibOptions {
                        include_notes: Some(include_notes),
                        ascii: None,
                    },
                )?
            } else {
                let mut opts = json!({ "includeNotes": include_notes });
                if format == "rdf" {
                    // Zotero RDF carries the links of an item and, for a whole library or
                    // collection export, the collection tree (not for a hand-picked selection)
                    io_export::link_attachments(&mut gathered);
                    if req_keys.as_ref().is_none_or(Vec::is_empty) {
                        opts["collections"] = Value::Array(io_export::rdf_collections(
                            db,
                            collection_key,
                            &keys,
                            library,
                        )?);
                    }
                }
                let items_json = serde_json::to_string(&gathered)?;
                let opts_json = serde_json::to_string(&opts)?;
                export_items_json(format, &items_json, Some(&opts_json))?
            };

            let _ = db_file;
            let mut base = "Exported Items".to_owned();
            if let Some(ck) = collection_key
                && req_keys.as_ref().is_none_or(Vec::is_empty)
            {
                if let Some(c) = zn_core::db::collections::get_collection(db, ck)? {
                    let s: String = c
                        .name
                        .chars()
                        .filter(|ch| !matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\x00'..='\x1f'))
                        .collect();
                    let cleaned = s.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !cleaned.is_empty() {
                        base = cleaned.chars().take(80).collect();
                    }
                }
            } else if req_keys.as_ref().is_none_or(Vec::is_empty) {
                base = "My Library".to_owned();
            }

            json_ok(
                200,
                &json!({
                    "filename": format!("{base}.{label_ext}"),
                    "contentType": content_type,
                    "text": text,
                    "count": keys.len(),
                }),
            )
        }
        _ => Ok(None),
    }
}

fn select_export_keys(
    db: &dyn SqlBackend,
    req_keys: Option<&[String]>,
    collection_key: Option<&str>,
    library: i64,
) -> CoreResult<Vec<String>> {
    if let Some(ks) = req_keys
        && !ks.is_empty()
    {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for k in ks {
            if !seen.insert(k.as_str()) {
                continue;
            }
            let rows = db.query_rows(
                "SELECT key, parent_key FROM items WHERE key = ? AND item_type NOT IN ('note', 'attachment', 'annotation')",
                &[SqlValue::Text(k.clone())],
            )?;
            if let Some(r) = rows.first()
                && r.get_str("parent_key").is_none_or(str::is_empty)
            {
                out.push(r.get_str("key").unwrap_or(k).to_owned());
            }
        }
        return Ok(out);
    }
    if let Some(ck) = collection_key {
        let sub_rows = db.query_rows(
            "WITH RECURSIVE c(key) AS (SELECT key FROM collections WHERE key = ?1 UNION SELECT k.key FROM collections k JOIN c ON k.parent_key = c.key) SELECT key FROM c",
            &[SqlValue::Text(ck.to_owned())],
        )?;
        if sub_rows.is_empty() {
            return Err(CoreError::http(404, "collection not found"));
        }
        let sub: Vec<String> = sub_rows
            .into_iter()
            .filter_map(|r| r.get_str("key").map(str::to_owned))
            .collect();
        let sub_json = serde_json::to_string(&sub)?;
        let rows = db.query_rows(
            "SELECT DISTINCT i.key, i.date_added FROM collection_items ci JOIN items i ON i.key = ci.item_key
             WHERE ci.collection_key IN (SELECT value FROM json_each(?)) AND i.deleted = 0 AND i.parent_key IS NULL
               AND i.item_type NOT IN ('note', 'attachment', 'annotation')
             ORDER BY i.date_added, i.key",
            &[SqlValue::Text(sub_json)],
        )?;
        return Ok(rows
            .into_iter()
            .filter_map(|r| r.get_str("key").map(str::to_owned))
            .collect());
    }
    let rows = db.query_rows(
        "SELECT i.key FROM items i WHERE i.deleted = 0 AND i.parent_key IS NULL AND i.library_id = ?
           AND i.item_type NOT IN ('note', 'attachment', 'annotation')
         ORDER BY i.date_added, i.key",
        &[SqlValue::Integer(library)],
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect())
}

fn gather_export_items(
    db: &dyn SqlBackend,
    keys: &[String],
    include_notes: bool,
) -> CoreResult<Vec<Value>> {
    let keys_json = serde_json::to_string(keys)?;
    let mut tags_by_item: HashMap<String, Vec<(String, i64)>> = HashMap::new();
    for r in db.query_rows(
        "SELECT item_key, tag, type FROM item_tags WHERE item_key IN (SELECT value FROM json_each(?)) ORDER BY item_key, tag COLLATE NOCASE",
        &[SqlValue::Text(keys_json.clone())],
    )? {
        if let (Some(ik), Some(t)) = (r.get_str("item_key"), r.get_str("tag")) {
            tags_by_item
                .entry(ik.to_owned())
                .or_default()
                .push((t.to_owned(), r.get_i64("type").unwrap_or(0)));
        }
    }

    // the files (stored paths) and the links (linked URLs) of every item's attachments; trashed ones are left out
    let mut attachments_by_item: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
    for r in db.query_rows(
        "SELECT i.parent_key AS parent_key, a.link_mode, a.path, a.url FROM attachments a JOIN items i ON i.key = a.item_key
         WHERE i.parent_key IN (SELECT value FROM json_each(?)) AND i.deleted = 0 ORDER BY i.parent_key, i.date_added, i.key",
        &[SqlValue::Text(keys_json)],
    )? {
        let Some(parent) = r.get_str("parent_key") else {
            continue;
        };
        let entry = attachments_by_item.entry(parent.to_owned()).or_default();
        if r.get_str("link_mode") == Some("linked_url") {
            if let Some(url) = r.get_str("url").filter(|u| !u.is_empty()) {
                entry.1.push(url.to_owned());
            }
        } else if let Some(path) = r.get_str("path").filter(|p| !p.is_empty()) {
            let shown = zn_core::files::storage::resolve_stored_path_with_base(Some(path), None)
                .unwrap_or_else(|| path.to_owned());
            entry.0.push(shown);
        }
    }

    let mut out = Vec::with_capacity(keys.len());
    for key in keys {
        let rows = db.query_rows(
            "SELECT data FROM items WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?;
        let Some(r) = rows.first() else {
            continue;
        };
        let data: Value = serde_json::from_str(r.get_str("data").unwrap_or("{}"))?;
        let item_tags = tags_by_item.remove(key).unwrap_or_default();
        let tags: Vec<String> = item_tags.iter().map(|(t, _)| t.clone()).collect();
        let auto_tags: Vec<String> = item_tags
            .iter()
            .filter(|(_, ty)| *ty == 1)
            .map(|(t, _)| t.clone())
            .collect();
        let mut note_html = Vec::new();
        let mut notes = Vec::new();
        if include_notes {
            for nr in db.query_rows(
                "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note' AND deleted = 0 ORDER BY date_added, key",
                &[SqlValue::Text(key.clone())],
            )? {
                if let Some(s) = nr.get_str("data")
                    && let Ok(nv) = serde_json::from_str::<Value>(s)
                    && let Some(html) = nv.get("note").and_then(Value::as_str)
                    && !html.is_empty()
                {
                    let plain = zn_core::extract::html::extract_html_text(html, None);
                    if !plain.is_empty() {
                        notes.push(plain);
                    }
                    note_html.push(html.to_owned());
                }
            }
        }
        let (files, links) = attachments_by_item.remove(key).unwrap_or_default();
        out.push(json!({
            "data": data,
            "tags": tags,
            "autoTags": auto_tags,
            "notes": notes,
            "noteHtml": note_html,
            "files": files,
            "links": links,
        }));
    }
    Ok(out)
}

fn fnv1a_b36(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in s.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    if h == 0 {
        return "0".to_owned();
    }
    let mut n = h;
    let mut buf = Vec::new();
    while n > 0 {
        let d = (n % 36) as u8;
        buf.push(if d < 10 { b'0' + d } else { b'a' + (d - 10) });
        n /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap_or_else(|_| "0".to_owned())
}

fn handle_bbt(db: &dyn SqlBackend, req: &ApiRequest) -> CoreResult<Option<ApiResponse>> {
    let route = req
        .path
        .strip_prefix("/api/bbt/")
        .unwrap_or("")
        .trim_end_matches('/');
    let method = req.method.as_str();

    match route {
        "settings" => {
            if method == "GET" {
                return json_ok(200, &get_bbt_settings(db)?);
            }
            if !matches!(method, "POST" | "PUT" | "PATCH") {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let b = read_json_object(req)?;
            let patch_val = b.get("patch").cloned().unwrap_or(Value::Object(b));
            let patch_obj = patch_val
                .as_object()
                .ok_or_else(|| CoreError::http(400, "body must be an object"))?;

            if let Some(Value::String(f)) = patch_obj.get("citekeyFormat")
                && let Err(e) = compile(f)
            {
                return Err(CoreError::http(400, format!("invalid formula: {}", e.message)));
            }
            if let Some(Value::String(p)) = patch_obj.get("postfix")
                && !valid_postfix(p)
            {
                return Err(CoreError::http(
                    400,
                    "postfix must contain exactly one of %(a)s, %(A)s or %(n)s",
                ));
            }

            let defaults = serde_json::to_value(BbtSettings::default())?;
            let defaults_map = defaults.as_object().unwrap();

            db.begin_transaction()?;
            let tx_res = (|| -> CoreResult<()> {
                for (k, v) in patch_obj {
                    let Some(def_v) = defaults_map.get(k) else {
                        return Err(CoreError::http(400, format!("unknown setting: {k}")));
                    };
                    let same_type = matches!(
                        (def_v, v),
                        (Value::String(_), Value::String(_))
                            | (Value::Bool(_), Value::Bool(_))
                            | (Value::Number(_), Value::Number(_))
                    );
                    if !same_type {
                        return Err(CoreError::http(400, format!("invalid type for setting {k}")));
                    }
                    if k == "doiAndUrl"
                        && !matches!(v.as_str(), Some("both" | "doi" | "url"))
                    {
                        return Err(CoreError::http(400, "doiAndUrl must be both, doi or url"));
                    }
                    if (k == "autoExportDelay" || k == "autoExportIdle")
                        && !v.as_f64().is_some_and(|n| (0.0..=86400.0).contains(&n))
                    {
                        return Err(CoreError::http(400, format!("{k} must be 0-86400 seconds")));
                    }
                    db.execute(
                        "INSERT INTO bbt_settings(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
                        &[
                            SqlValue::Text(k.clone()),
                            SqlValue::Text(serde_json::to_string(v)?),
                        ],
                    )?;
                }
                Ok(())
            })();
            if let Err(e) = tx_res {
                let _ = db.rollback();
                return Err(e);
            }
            db.commit()?;

            let settings = get_bbt_settings(db)?;
            let fv = fnv1a_b36(
                &json!([
                    settings.citekey_format,
                    settings.citekey_fold,
                    settings.citekey_unsafe_chars,
                    settings.skip_words,
                    settings.postfix,
                    settings.key_case_insensitive
                ])
                .to_string(),
            );
            let stale = db
                .query_rows(
                    "SELECT count(*) AS n FROM bbt_keys WHERE pinned = 0 AND formula <> ?",
                    &[SqlValue::Text(fv)],
                )?
                .first()
                .and_then(|r| r.get_i64("n"))
                .unwrap_or(0);
            json_ok(
                200,
                &json!({ "settings": settings, "staleKeys": stale, "formulaError": null }),
            )
        }
        "formula" if method == "POST" => {
            let b = read_json_object(req)?;
            let formula = b
                .get("formula")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::http(400, "formula is required"))?;
            let compiled = match compile(formula) {
                Ok(c) => c,
                Err(e) => {
                    return json_ok(
                        200,
                        &json!({ "ok": false, "error": e.message, "position": e.position }),
                    )
                }
            };
            let item_val: Value = if let Some(ik) = b.get("itemKey").and_then(Value::as_str) {
                db.query_rows(
                    "SELECT data FROM items WHERE key = ?",
                    &[SqlValue::Text(ik.to_owned())],
                )?
                .first()
                .and_then(|r| r.get_str("data"))
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_else(sample_bbt_item)
            } else {
                sample_bbt_item()
            };
            let mut s = get_bbt_settings(db)?;
            s.citekey_format = formula.to_owned();
            let cfg = formula_config_from_settings(&s);
            match generate(&compiled, &item_val, &cfg) {
                Ok(g) => {
                    let mut preview: String = g.text.chars().filter(|&c| c != MARK).collect();
                    if preview.is_empty() {
                        preview = item_val
                            .get("key")
                            .and_then(Value::as_str)
                            .unwrap_or("SAMPLE00")
                            .to_owned();
                    }
                    json_ok(200, &json!({ "ok": true, "preview": preview }))
                }
                Err(e) => json_ok(200, &json!({ "ok": false, "error": e.message })),
            }
        }
        "keys" if method == "GET" => {
            let items = csv_param(req, "items");
            if items.len() > 5000 {
                return Err(CoreError::http(400, "too many items"));
            }
            let keys = get_key_infos(db, &items)?;
            json_ok(200, &json!({ "keys": keys }))
        }
        "pin" if method == "POST" => {
            let b = read_json_object(req)?;
            let item_key = b
                .get("itemKey")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CoreError::http(400, "itemKey is required"))?;
            let supplied = b
                .get("key")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let raw_key = if let Some(k) = supplied {
                k.to_owned()
            } else {
                get_key_infos(db, &[item_key.to_owned()])?
                    .get(item_key)
                    .and_then(|o| o.as_ref())
                    .map(|ki| ki.key.clone())
                    .ok_or_else(|| {
                        CoreError::http(404, "item has no citation key (is it a regular item?)")
                    })?
            };
            let clean: String = raw_key.chars().filter(|c| !c.is_whitespace()).collect();
            if clean.is_empty() {
                return Err(CoreError::http(400, "citation key is empty"));
            }
            if clean
                .chars()
                .any(|c| matches!(c, '{' | '}' | '(' | ')' | ',' | '=' | '#' | '%' | '\\' | '"' | '\'' | '~'))
            {
                return Err(CoreError::http(
                    400,
                    "citation key contains characters that are not allowed in Bib(La)TeX keys",
                ));
            }
            let rows = db.query_rows(
                "SELECT data FROM items WHERE key = ?",
                &[SqlValue::Text(item_key.to_owned())],
            )?;
            let Some(row) = rows.first() else {
                return Err(CoreError::http(404, "item not found"));
            };
            let data: Value = serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
            let mut patch = Map::new();
            if data.get("citationKey").and_then(Value::as_str) != Some(clean.as_str()) {
                patch.insert("citationKey".into(), Value::String(clean));
            }
            if let Some(extra) = data.get("extra").and_then(Value::as_str)
                && !parse_extra(Some(extra)).citation_key.is_empty()
            {
                patch.insert(
                    "extra".into(),
                    Value::String(strip_citation_key_line(extra)),
                );
            }
            if !patch.is_empty() {
                patch_item(db, item_key, &patch)?;
            }
            let info = get_key_infos(db, &[item_key.to_owned()])?
                .get(item_key)
                .cloned()
                .flatten()
                .ok_or_else(|| CoreError::http(404, "item not found"))?;
            json_ok(200, &info)
        }
        "unpin" if method == "POST" => {
            let b = read_json_object(req)?;
            let item_key = b
                .get("itemKey")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CoreError::http(400, "itemKey is required"))?;
            let rows = db.query_rows(
                "SELECT data FROM items WHERE key = ?",
                &[SqlValue::Text(item_key.to_owned())],
            )?;
            let Some(row) = rows.first() else {
                return Err(CoreError::http(404, "item not found"));
            };
            let data: Value = serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
            let mut patch = Map::new();
            if data
                .get("citationKey")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                patch.insert("citationKey".into(), Value::String(String::new()));
            }
            if let Some(extra) = data.get("extra").and_then(Value::as_str)
                && !parse_extra(Some(extra)).citation_key.is_empty()
            {
                patch.insert(
                    "extra".into(),
                    Value::String(strip_citation_key_line(extra)),
                );
            }
            if !patch.is_empty() {
                patch_item(db, item_key, &patch)?;
            }
            db.execute(
                "DELETE FROM bbt_keys WHERE item_key = ? AND pinned = 1",
                &[SqlValue::Text(item_key.to_owned())],
            )?;
            refresh_keys(db, Some(&[item_key.to_owned()]))?;
            let info = get_key_infos(db, &[item_key.to_owned()])?
                .get(item_key)
                .cloned()
                .flatten()
                .ok_or_else(|| CoreError::http(404, "item not found"))?;
            json_ok(200, &info)
        }
        "refresh" if method == "POST" => {
            let b = read_json_object(req)?;
            let items = match b.get("items") {
                None | Some(Value::Null) => None,
                Some(v) => Some(string_array(Some(v), "items")?),
            };
            let updated = refresh_keys(db, items.as_deref())?;
            json_ok(200, &json!({ "updated": updated }))
        }
        "cite" if method == "POST" => {
            let b = read_json_object(req)?;
            let item_keys = string_array(b.get("items"), "items")?;
            let s = get_bbt_settings(db)?;
            let format = b
                .get("format")
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    serde_json::to_value(s.quick_copy)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_else(|| "latex".to_owned())
                });
            let command = b
                .get("command")
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .unwrap_or(s.cite_command);
            let infos = get_key_infos(db, &item_keys)?;
            let picks: Vec<Pick> = item_keys
                .iter()
                .filter_map(|ik| {
                    infos
                        .get(ik)
                        .and_then(|o| o.as_ref())
                        .map(|ki| Pick {
                            item_key: ik.clone(),
                            citation_key: ki.key.clone(),
                            locator: None,
                            label: None,
                            prefix: None,
                            suffix: None,
                            suppress_author: None,
                        })
                })
                .collect();
            if picks.is_empty() {
                return Err(CoreError::http(404, "none of these items has a citation key"));
            }
            let mut params = BTreeMap::new();
            // Quick Copy: pandoc is the bracketed form [@key]; the plain form is the "textcite" format (@key).
            if format == "pandoc" {
                params.insert("brackets".to_owned(), "1".to_owned());
            }
            params.insert("format".to_owned(), format);
            params.insert("command".to_owned(), command);
            let text = format_picks(&picks, &params)?;
            json_ok(200, &json!({ "text": text }))
        }
        _ => Ok(None),
    }
}

fn sample_bbt_item() -> Value {
    json!({
        "key": "SAMPLE00",
        "itemType": "journalArticle",
        "title": "Deep learning for chest radiology: a systematic review",
        "creators": [
            { "creatorType": "author", "firstName": "Ann", "lastName": "Smith" },
            { "creatorType": "author", "firstName": "Bob", "lastName": "Jones" }
        ],
        "date": "2020-05-01",
        "publicationTitle": "Journal of Imaging"
    })
}

#[path = "io_export.rs"]
mod io_export;

#[cfg(test)]
#[path = "io_tests.rs"]
mod io_tests;

#[cfg(test)]
#[path = "api_bbt_tests.rs"]
mod api_bbt_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition_is_quote_aware() {
        let h = "Content-Disposition: form-data; name=\"path\"; filename=\"a;name=zzz\"";
        assert_eq!(parse_content_disposition(h), Some(("path".to_owned(), true)));
        let dup = "Content-Disposition: form-data; name=\"a\"; name=\"b\"";
        assert_eq!(parse_content_disposition(dup), Some(("a".to_owned(), false)));
    }

    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zn_core::connector::attachments::{store_web_attachment, StoreOpts};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let id = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("zn-host-api-{tag}-{}-{id}", std::process::id()));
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

    fn call_api(
        db: &RusqliteBackend,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        ct: Option<&str>,
    ) -> (u16, Value, String, BTreeMap<String, String>) {
        let mut headers = BTreeMap::new();
        if let Some(c) = ct {
            headers.insert("Content-Type".into(), c.to_owned());
        }
        let r = forward_api(
            &mut &*db,
            ApiCall {
                http: method.to_owned(),
                path: path.to_owned(),
                headers,
                body: body.map(|b| b.to_vec()),
            },
            None,
        );
        let text = String::from_utf8_lossy(&r.body).into_owned();
        let json = serde_json::from_slice(&r.body).unwrap_or(Value::Null);
        (r.status, json, text, r.headers)
    }

    #[test]
    fn items_lookup_route_finds_existing_items_before_the_key_route() {
        assert_eq!(
            api_refusal("GET", "/api/items/lookup?doi=10.1000%2Fabc&url=https%3A%2F%2Fa.org%2Fx"),
            None
        );
        assert_eq!(api_refusal("POST", "/api/items/lookup"), Some("method not allowed".into()));
        assert!(api_refusal("GET", "/api/items/lookup?q=x").is_some());

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Known paper",
                "DOI": "10.1000/Known.1",
                "url": "https://journal.example/paper"
            })
            .as_object()
            .unwrap(),
            None,
            CreateItemOptions {
                key: Some("KNOWN001".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let (st, j, _, _) = call_api(&db, "GET", "/api/items/lookup?doi=https%3A%2F%2Fdoi.org%2F10.1000%2Fknown.1", None, None);
        assert_eq!(st, 200);
        assert_eq!(j["found"], true);
        assert_eq!(j["item"]["key"], "KNOWN001");
        assert_eq!(j["item"]["itemType"], "journalArticle");
        assert_eq!(j["item"]["collections"], json!([]));
        assert!(j["item"].get("pdfAttachment").is_none());

        let (st, j, _, _) = call_api(
            &db,
            "GET",
            "/api/items/lookup?url=http%3A%2F%2Fwww.journal.example%2Fpaper%2F%3Futm_source%3Dx",
            None,
            None,
        );
        assert_eq!(st, 200);
        assert_eq!(j["item"]["key"], "KNOWN001");

        let (st, j, _, _) = call_api(&db, "GET", "/api/items/lookup?pmid=1", None, None);
        assert_eq!(st, 200);
        assert_eq!(j, json!({ "found": false, "item": null }));

        let (st, _, _, _) = call_api(&db, "GET", "/api/items/lookup", None, None);
        assert_eq!(st, 400);
        let (st, _, _, _) = call_api(&db, "GET", "/api/items/lookup?doi=10.1%2Fx&library=999", None, None);
        assert_eq!(st, 404);
    }

    #[test]
    fn allowlist_and_canonicalization_parity() {
        assert_eq!(api_refusal("get", "/api/items"), None);
        assert_eq!(api_refusal("HEAD", "/api/attachments/ABCD1234/file"), None);
        assert_eq!(api_refusal("POST", "/api/ui/selection"), None);
        assert_eq!(api_refusal("PATCH", "/api/items/ABCD1234"), None);
        assert_eq!(api_refusal("PUT", "/api/tag-colors"), None);
        assert_eq!(api_refusal("PUT", "/api/attachments/ABCD1234/annotations"), None);
        assert_eq!(api_refusal("PUT", "/api/attachments/ABCD1234/file"), None);
        assert_eq!(api_refusal("POST", "/api/maintenance/empty-trash"), None);

        for bad_route in [
            ("POST", "/api/ui/reveal"),
            ("POST", "/api/open-url"),
            ("POST", "/api/attachments/ABCD1234/open-external"),
            ("POST", "/api/files/pick-folder"),
            ("GET", "/api/files/settings"),
            ("POST", "/api/io/mendeley"),
            ("GET", "/api/sync"),
            ("POST", "/api/websync/start"),
            ("GET", "/api/integrations"),
            ("PUT", "/api/attachments/../items"),
            ("GET", "/apix"),
            ("GET", "/api"),
            ("GET", "/api/"),
            ("GET", "/connector/ping"),
        ] {
            assert!(
                api_refusal(bad_route.0, bad_route.1).is_some(),
                "expected refusal for {:?}",
                bad_route
            );
        }

        let r = resolve_api("GET", Some("/api/%69tems?q=a+b&limit=%31")).unwrap();
        assert_eq!(r.url, "http://127.0.0.1/api/items?q=a+b&limit=1");

        for malformed in [
            "/api//items",
            "/api/items/",
            "/api/./items",
            "/api/items/.",
            "/api/%2e/items",
            "/api/items/%2e%2e",
            "/api/items%2FABCD1234",
            "/api/items%5CABCD1234",
            "/api\\items",
            "/api/items%00",
            "/api/items\0",
            "/api/items/%zz",
            "/api/items/%E0%A4%A",
            "/api/items#x",
            "/api/ite ms",
            "/api/itéms",
            "api/items",
        ] {
            assert_eq!(resolve_api("GET", Some(malformed)).unwrap_err().status, 400);
        }

        assert_eq!(
            resolve_api("GET", Some("/api/items?limit=1&limit=2"))
                .unwrap_err()
                .status,
            400
        );
        assert_eq!(
            resolve_api("POST", Some("/api/attachments/ABCD1234/annotations"))
                .unwrap_err()
                .status,
            405
        );
        assert_eq!(
            resolve_api("DELETE", Some("/api/cite/styles/a..b")).is_ok(),
            true
        );
        assert_eq!(
            resolve_api("DELETE", Some("/api/cite/styles/.hidden"))
                .unwrap_err()
                .status,
            403
        );
    }

    #[test]
    fn local_path_field_and_check_body_refuse_paths_and_bad_payloads() {
        assert_eq!(
            local_path_field(
                &json!({"position": {"pageIndex": 0, "paths": [[1, 2]]}}),
                0,
                &[]
            ),
            None
        );
        assert_eq!(
            local_path_field(&json!({"a": {"b": [{"c": {"basePath": "x"}}]}}), 0, &[]),
            Some("basePath".into())
        );
        assert_eq!(
            local_path_field(&json!({"mode": "LINKED_FILE"}), 0, &[]),
            Some("mode".into())
        );
        assert_eq!(
            local_path_field(&json!({"dir": "asc"}), 0, &["dir"]),
            None
        );

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (st, j, _, _) = call_api(
            &db,
            "POST",
            "/api/add/file",
            Some(br#"{"name":"x.pdf","path":"C:/secret.txt","mode":"linked_file"}"#),
            Some("application/json"),
        );
        assert_eq!(st, 403);
        assert!(j["error"].as_str().unwrap().contains("`path`"));

        // Invalid JSON -> 400
        let (st2, _, _, _) = call_api(
            &db,
            "POST",
            "/api/io/import",
            Some(b"{\"a\":1}{\"path\":\"x\"}"),
            Some("application/json"),
        );
        assert_eq!(st2, 400);

        // Multipart declared, JSON sent -> 400
        let (st3, _, _, _) = call_api(
            &db,
            "POST",
            "/api/add/file",
            Some(br#"{"path":"x"}"#),
            Some("multipart/form-data; boundary=x"),
        );
        assert_eq!(st3, 400);

        // Multipart with `path` field -> 403
        let mp = "--b1\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nhi\r\n--b1\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\nC:/secret.txt\r\n--b1--\r\n";
        let (st4, _, _, _) = call_api(
            &db,
            "POST",
            "/api/add/file",
            Some(mp.as_bytes()),
            Some("multipart/form-data; boundary=b1"),
        );
        assert_eq!(st4, 403);
    }

    #[test]
    fn forward_api_crud_attachments_ranges_and_io() {
        let tmp = TempDir::new("crud");
        let db_path = tmp.0.join("library.sqlite");
        let db_str = db_path.to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();

        let (st, created, _, _) = call_api(
            &db,
            "POST",
            "/api/items",
            Some(br#"{"data":{"itemType":"journalArticle","title":"Fixture article","date":"2024"}}"#),
            Some("application/json"),
        );
        assert_eq!(st, 201);
        let item_key = created["data"]["key"].as_str().unwrap().to_owned();

        let pdf_bytes = b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";
        let att_key = store_web_attachment(
            &db,
            Some(&db_str),
            &StoreOpts {
                parent_key: Some(&item_key),
                library_id: None,
                collection_key: None,
                bytes: pdf_bytes,
                url: "https://example.org/a.pdf",
                title: Some("Fixture PDF"),
                content_type: "application/pdf",
                filename: Some("Fixture.pdf"),
            },
        )
        .unwrap();

        // Range request + HEAD
        let mut range_hdrs = BTreeMap::new();
        range_hdrs.insert("Range".into(), "bytes=0-7".into());
        let range_res = forward_api(
            &mut &db,
            ApiCall {
                http: "GET".into(),
                path: format!("/api/attachments/{att_key}/file"),
                headers: range_hdrs,
                body: None,
            },
            None,
        );
        assert_eq!(range_res.status, 206);
        assert_eq!(range_res.body, b"%PDF-1.4");
        assert_eq!(
            range_res.headers.get("content-range").map(String::as_str),
            Some(&*format!("bytes 0-7/{}", pdf_bytes.len()))
        );

        let (head_st, _, head_txt, _) = call_api(
            &db,
            "HEAD",
            &format!("/api/attachments/{att_key}/file"),
            None,
            None,
        );
        assert_eq!(head_st, 200);
        assert!(head_txt.is_empty());

        // IO import & export
        let ris = "TY  - JOUR\nTI  - Imported RIS\nPY  - 2025\nER  - \n";
        let imp_body = serde_json::to_vec(&json!({ "text": ris, "format": "ris", "collectionName": null })).unwrap();
        let (imp_st, imp_j, _, _) = call_api(&db, "POST", "/api/io/import", Some(&imp_body), Some("application/json"));
        assert_eq!(imp_st, 200);
        assert_eq!(imp_j["created"], 1);

        let exp_body = serde_json::to_vec(&json!({ "keys": [item_key], "format": "ris" })).unwrap();
        let (exp_st, exp_j, _, _) = call_api(&db, "POST", "/api/io/export", Some(&exp_body), Some("application/json"));
        assert_eq!(exp_st, 200);
        assert!(exp_j["text"].as_str().unwrap().contains("Fixture article"));

        // BBT formula + settings
        let (bbt_st, bbt_j, _, _) = call_api(
            &db,
            "POST",
            "/api/bbt/formula",
            Some(br#"{"formula":"auth + year"}"#),
            Some("application/json"),
        );
        assert_eq!(bbt_st, 200);
        assert_eq!(bbt_j["ok"], true);

        // Translators status (200) and sync (501 desktop-only) in native host
        let (tr_st, tr_j, _, _) = call_api(&db, "GET", "/api/translators/status", None, None);
        assert_eq!(tr_st, 200);
        assert!(tr_j.get("installed").and_then(Value::as_bool).is_some());
        assert_eq!(tr_j["autoDownloadEnabled"], false);
        assert!(
            tr_j.get("translatorDir").is_none(),
            "native host must not leak local filesystem paths"
        );

        let (sync_st, sync_j, _, _) = call_api(
            &db,
            "POST",
            "/api/translators/sync",
            Some(b"{}"),
            Some("application/json"),
        );
        assert_eq!(sync_st, 501);
        assert!(sync_j["error"]
            .as_str()
            .unwrap()
            .contains("desktop app"));

        // Compact gzipped metadata SQLite snapshot for extension Open Library (full allowlist + handler)
        let snap_res = forward_api(
            &mut &db,
            ApiCall {
                http: "GET".to_owned(),
                path: "/api/browser/db".to_owned(),
                headers: BTreeMap::new(),
                body: None,
            },
            None,
        );
        assert_eq!(snap_res.status, 200);
        assert_eq!(
            snap_res.headers.get("content-type").map(String::as_str),
            Some("application/x-sqlite3+gzip")
        );
        assert!(snap_res.body.starts_with(&[0x1f, 0x8b]));
        let raw_sqlite = zn_core::gunzip(&snap_res.body).expect("gunzip snapshot");
        assert!(raw_sqlite.starts_with(b"SQLite format 3\0"));

        // ETag + 304 + cache: a repeat request with the ETag is a bodyless 304.
        let etag = snap_res.headers.get("etag").cloned().expect("snapshot etag");
        let snap_call = |extra: &[(&str, &str)], path: &str| {
            let mut headers = BTreeMap::new();
            for (k, v) in extra {
                headers.insert((*k).to_owned(), (*v).to_owned());
            }
            forward_api(
                &mut &db,
                ApiCall {
                    http: "GET".to_owned(),
                    path: path.to_owned(),
                    headers,
                    body: None,
                },
                None,
            )
        };
        let same = snap_call(&[("If-None-Match", etag.as_str())], "/api/browser/db");
        assert_eq!(same.status, 304);
        assert!(same.body.is_empty());
        assert_eq!(same.headers.get("etag"), Some(&etag));
        let again = snap_call(&[], "/api/browser/db");
        assert_eq!(again.status, 200);
        assert_eq!(again.body, snap_res.body, "cached snapshot is served unchanged");

        // Raw mode: `?raw=1`, or Accept-Encoding without gzip, skips compression.
        let raw_res = snap_call(&[], "/api/browser/db?raw=1");
        assert_eq!(raw_res.status, 200);
        assert_eq!(
            raw_res.headers.get("content-type").map(String::as_str),
            Some("application/vnd.sqlite3")
        );
        assert!(raw_res.body.starts_with(b"SQLite format 3\0"));
        assert_ne!(raw_res.headers.get("etag"), Some(&etag));
        let identity = snap_call(&[("Accept-Encoding", "identity")], "/api/browser/db");
        assert!(identity.body.starts_with(b"SQLite format 3\0"));
        let gzip_ok = snap_call(&[("Accept-Encoding", "gzip, br")], "/api/browser/db");
        assert!(gzip_ok.body.starts_with(&[0x1f, 0x8b]));
        // A gzip ETag never validates the raw representation.
        let cross = snap_call(&[("If-None-Match", etag.as_str())], "/api/browser/db?raw=1");
        assert_eq!(cross.status, 200);

        // A library change moves the ETag, so the old one no longer yields 304.
        let (new_st, _, _, _) = call_api(
            &db,
            "POST",
            "/api/items",
            Some(br#"{"data":{"itemType":"book","title":"Added after snapshot"}}"#),
            Some("application/json"),
        );
        assert_eq!(new_st, 201);
        let stale = snap_call(&[("If-None-Match", etag.as_str())], "/api/browser/db");
        assert_eq!(stale.status, 200);
        assert_ne!(stale.headers.get("etag"), Some(&etag));
    }

    #[test]
    fn accept_encoding_and_etag_matching() {
        assert!(accepts_gzip("gzip, deflate, br"));
        assert!(accepts_gzip("deflate, GZIP;q=0.5"));
        assert!(!accepts_gzip("gzip;q=0"));
        assert!(!accepts_gzip("identity"));
        assert!(!accepts_gzip(""));
        assert!(etag_matches("W/\"a\"", "W/\"a\""));
        assert!(etag_matches("\"x\", W/\"a\"", "W/\"a\""));
        assert!(etag_matches("*", "W/\"a\""));
        assert!(!etag_matches("W/\"b\"", "W/\"a\""));
    }
}
