//! Strict positive typed projection builders and defense-in-depth scrubbing.
//!
//! Primary leakage prevention is structural: every read tool emits a closed,
//! broker-constructed JSON object derived from a strongly typed [`HostReadOutput`]
//! variant, so unknown host fields (paths, tokens, raw search totals) cannot
//! cross the boundary. Secondary defense-in-depth scrubs embedded `file://` URIs,
//! OS absolute paths, and registered secret strings from emitted text fields.

use serde_json::{Value, json};

use crate::error::BrokerError;
use crate::evidence::CitationRef;
use crate::host::{
    AnnotationProjection, AnnotationsProjection, AttachmentSummaryProjection, CreatorProjection,
    FulltextProjection, HostReadOutput, ItemProjection, NoteSummaryProjection,
    PaperFigureProjection, PaperFigureSummaryProjection, PaperFindHitProjection,
    PaperFindProjection, PaperLineProjection, PaperReadProjection, PaperSectionProjection,
    PassageHitProjection, PassagesSearchProjection, PdfInspectProjection, PdfOutlineEntry,
    PdfPageImageProjection, ScopedReadRequest, SearchHitKind, SearchHitProjection,
    SearchProjection,
};
use crate::policy::{MAX_PAPER_CHARS, MAX_PAPER_FIND_LIMIT, MAX_PAPER_LINES};
use crate::scope::{AttachmentKey, ItemKey, ResourceTarget, SessionScope};

/// Prompt-injection framing metadata flag matching Zinc's `zn-mcp` convention.
pub const UNTRUSTED_META_KEY: &str = "untrustedContent";

/// Broker-projected MCP result ready to emit to an untrusted caller.
#[derive(Debug, Clone)]
pub(crate) struct ProjectedToolOutput {
    pub structured_content: Value,
    pub image: Option<(String, String)>,
}

/// Normalize a JSON object field name for case-insensitive matching without punctuation.
fn normalize_key(key: &str) -> String {
    key.bytes()
        .filter(|b| b.is_ascii_alphanumeric())
        .map(|b| b.to_ascii_lowercase() as char)
        .collect()
}

/// Returns `true` for argument/metadata field names that carry local paths, URIs, or secrets/tokens.
pub(crate) fn looks_like_forbidden_key(key: &str) -> bool {
    is_forbidden_input_key(key)
}

fn is_forbidden_input_key(key: &str) -> bool {
    let norm = normalize_key(key);
    matches!(
        norm.as_str(),
        "path"
            | "filepath"
            | "localpath"
            | "absolutepath"
            | "attachmentpath"
            | "storedpath"
            | "resolvedpath"
            | "basedir"
            | "datadir"
            | "dbpath"
            | "databasepath"
            | "storagepath"
            | "settingsdir"
            | "fileurl"
            | "fileuri"
            | "token"
            | "apitoken"
            | "connectortoken"
            | "bearertoken"
            | "accesstoken"
            | "refreshtoken"
            | "sessiontoken"
            | "authoritytoken"
            | "xzinctoken"
            | "authorization"
            | "apikey"
            | "secret"
            | "password"
            | "cookie"
            | "setcookie"
    )
}

/// Returns `true` if `s` looks like a local filesystem path or `file://` URI.
pub(crate) fn looks_like_local_path_or_file_uri(s: &str) -> bool {
    let lower = s.trim_start().to_ascii_lowercase();
    if lower.starts_with("file://") || lower.starts_with("file:\\") || lower.starts_with("\\\\") {
        return true;
    }
    let bytes = s.trim_start().as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return true;
    }
    for prefix in [
        "/users/",
        "/home/",
        "/var/",
        "/tmp/",
        "/etc/",
        "/opt/",
        "/root/",
        "/private/",
        "/volumes/",
        "/mnt/",
        "/srv/",
        "/usr/",
        "/library/",
        "/appdata/",
    ] {
        if lower.starts_with(prefix) {
            return true;
        }
    }
    s.contains("../") || s.contains("..\\")
}

/// Reject forbidden path/token field names, embedded `file://` / `library.sqlite`,
/// and registered secret material in untrusted caller arguments.
pub(crate) fn contains_forbidden_input_value(
    val: &Value,
    forbidden_secrets: &[String],
) -> Result<(), BrokerError> {
    match val {
        Value::String(s) => {
            for secret in forbidden_secrets {
                if !secret.is_empty() && s.contains(secret.as_str()) {
                    return Err(BrokerError::InvalidArgument(
                        "forbidden token material in arguments",
                    ));
                }
            }
            let lower = s.to_ascii_lowercase();
            if looks_like_local_path_or_file_uri(s)
                || lower.contains("file://")
                || lower.contains("file:\\")
                || lower.contains("library.sqlite")
            {
                return Err(BrokerError::InvalidArgument(
                    "local paths and file URIs are not permitted",
                ));
            }
            Ok(())
        }
        Value::Array(arr) => {
            for item in arr {
                contains_forbidden_input_value(item, forbidden_secrets)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (k, v) in map {
                if is_forbidden_input_key(k) {
                    return Err(BrokerError::InvalidArgument(
                        "forbidden path or token field in arguments",
                    ));
                }
                contains_forbidden_input_value(v, forbidden_secrets)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Defense-in-depth scrubbing of embedded secrets, `file://` URIs, and OS paths
/// inside already positively projected string fields.
fn scrub_text(input: &str, forbidden_secrets: &[String]) -> String {
    let mut out = input.to_owned();
    for secret in forbidden_secrets {
        if secret.len() >= 8 && out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), "[REDACTED]");
        }
    }
    scrub_path_spans(&out)
}

fn scrub_opt_text(input: &Option<String>, forbidden_secrets: &[String]) -> Option<String> {
    input.as_deref().map(|s| scrub_text(s, forbidden_secrets))
}

fn scrub_http_url(input: &Option<String>, forbidden_secrets: &[String]) -> Option<String> {
    let s = input.as_deref()?.trim();
    let lower = s.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return None;
    }
    if forbidden_secrets
        .iter()
        .any(|sec| sec.len() >= 8 && s.contains(sec.as_str()))
    {
        return None;
    }
    Some(s.to_owned())
}

fn scrub_path_spans(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let chars: Vec<(usize, char)> = input.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (byte_idx, ch) = chars[i];
        let rest = &input[byte_idx..];
        let at_boundary = i == 0 || {
            let prev = chars[i - 1].1;
            prev.is_whitespace() || matches!(prev, '"' | '\'' | '(' | '[' | '{' | '=' | ',' | ';')
        };
        if at_boundary && let Some(end_byte) = match_sensitive_span(rest) {
            result.push_str("[REDACTED_PATH]");
            let target = byte_idx + end_byte;
            while i < chars.len() && chars[i].0 < target {
                i += 1;
            }
            continue;
        }
        result.push(ch);
        i += 1;
    }
    result
}

fn match_sensitive_span(rest: &str) -> Option<usize> {
    let lower = rest.to_ascii_lowercase();
    let is_sensitive = lower.starts_with("file://")
        || lower.starts_with("file:\\")
        || lower.starts_with("\\\\")
        || {
            let b = rest.as_bytes();
            b.len() >= 3
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && (b[2] == b'\\' || b[2] == b'/')
        }
        || [
            "/users/",
            "/home/",
            "/var/",
            "/tmp/",
            "/etc/",
            "/opt/",
            "/root/",
            "/private/",
            "/volumes/",
            "/mnt/",
            "/srv/",
            "/library/",
        ]
        .iter()
        .any(|p| lower.starts_with(p));
    if !is_sensitive {
        return None;
    }
    let mut end = rest.len();
    for (idx, c) in rest.char_indices() {
        if c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '}' | ',' | ';') {
            end = idx;
            break;
        }
    }
    Some(end)
}

/// Validate and positively project a [`HostReadOutput`] against both the
/// requested [`ScopedReadRequest`] and the session's [`SessionScope`].
///
/// Fails closed with [`BrokerError::ScopeLeakageDetected`] if the host returns
/// the wrong variant, wrong library, or an unexpected primary resource key.
pub(crate) fn project_read_output(
    req: &ScopedReadRequest,
    output: HostReadOutput,
    scope: &SessionScope,
    forbidden_secrets: &[String],
) -> Result<ProjectedToolOutput, BrokerError> {
    match (req, output) {
        (ScopedReadRequest::GetItem { target }, HostReadOutput::Item(item)) => {
            verify_expected_item(target, &item.library_id, &item.key, &item.item_type, scope)?;
            Ok(ProjectedToolOutput {
                structured_content: project_item(&item, scope, forbidden_secrets),
                image: None,
            })
        }
        (ScopedReadRequest::GetItem { target }, HostReadOutput::Attachment(att)) => {
            verify_expected_attachment(target, &att.library_id, &att.key, None, scope)?;
            Ok(ProjectedToolOutput {
                structured_content: project_attachment(&att, forbidden_secrets),
                image: None,
            })
        }
        (ScopedReadRequest::GetFulltext { target, .. }, HostReadOutput::Fulltext(ft)) => {
            verify_fulltext_target(target, &ft, scope)?;
            Ok(ProjectedToolOutput {
                structured_content: project_fulltext(&ft, forbidden_secrets),
                image: None,
            })
        }
        (ScopedReadRequest::GetAnnotations { .. }, HostReadOutput::Annotations(anns)) => {
            if anns.library_id != scope.library_id {
                return Err(BrokerError::ScopeLeakageDetected);
            }
            Ok(ProjectedToolOutput {
                structured_content: project_annotations(&anns, scope, forbidden_secrets),
                image: None,
            })
        }
        (ScopedReadRequest::PdfInspect { target, .. }, HostReadOutput::PdfInspect(pdf)) => {
            verify_expected_attachment(
                target,
                &pdf.library_id,
                &pdf.attachment_key,
                pdf.parent_item_key.as_ref(),
                scope,
            )?;
            Ok(ProjectedToolOutput {
                structured_content: project_pdf_inspect(&pdf, scope, forbidden_secrets),
                image: None,
            })
        }
        (ScopedReadRequest::PdfRenderPage { target, .. }, HostReadOutput::PdfRenderPage(img)) => {
            verify_expected_attachment(
                target,
                &img.library_id,
                &img.attachment_key,
                img.parent_item_key.as_ref(),
                scope,
            )?;
            let mime = match img.mime_type.as_str() {
                "image/png" | "image/jpeg" | "image/webp" => img.mime_type.clone(),
                _ => return Err(BrokerError::ScopeLeakageDetected),
            };
            let structured = project_pdf_image_meta(&img, &mime);
            Ok(ProjectedToolOutput {
                structured_content: structured,
                image: Some((mime, img.data_base64)),
            })
        }
        (ScopedReadRequest::SearchLibrary { .. }, HostReadOutput::Search(search)) => {
            if search.library_id != scope.library_id {
                return Err(BrokerError::ScopeLeakageDetected);
            }
            Ok(ProjectedToolOutput {
                structured_content: project_search(&search, scope, forbidden_secrets),
                image: None,
            })
        }
        (ScopedReadRequest::ReadPaper { target, .. }, HostReadOutput::PaperRead(paper)) => {
            verify_expected_attachment(
                target,
                &paper.library_id,
                &paper.attachment_key,
                paper.parent_item_key.as_ref(),
                scope,
            )?;
            Ok(ProjectedToolOutput {
                structured_content: project_paper_read(&paper, scope, forbidden_secrets),
                image: None,
            })
        }
        (ScopedReadRequest::FindInPaper { target, .. }, HostReadOutput::PaperFind(found)) => {
            verify_expected_attachment(
                target,
                &found.library_id,
                &found.attachment_key,
                found.parent_item_key.as_ref(),
                scope,
            )?;
            Ok(ProjectedToolOutput {
                structured_content: project_paper_find(&found, scope, forbidden_secrets),
                image: None,
            })
        }
        (ScopedReadRequest::GetFigure { target, .. }, HostReadOutput::PaperFigure(fig)) => {
            verify_expected_attachment(
                target,
                &fig.library_id,
                &fig.attachment_key,
                fig.parent_item_key.as_ref(),
                scope,
            )?;
            let image = match (&fig.mime_type, &fig.data_base64) {
                (Some(mime), Some(data)) if !data.is_empty() => match mime.as_str() {
                    "image/png" | "image/jpeg" | "image/webp" => {
                        Some((mime.clone(), data.clone()))
                    }
                    _ => return Err(BrokerError::ScopeLeakageDetected),
                },
                (None, None) | (Some(_), None) | (None, Some(_)) => None,
                _ => None,
            };
            Ok(ProjectedToolOutput {
                structured_content: project_paper_figure(
                    &fig,
                    image.as_ref().map(|(m, _)| m.as_str()),
                    scope,
                    forbidden_secrets,
                ),
                image,
            })
        }
        (ScopedReadRequest::SearchPassages { .. }, HostReadOutput::Passages(passages)) => {
            if passages.library_id != scope.library_id {
                return Err(BrokerError::ScopeLeakageDetected);
            }
            Ok(ProjectedToolOutput {
                structured_content: project_passages_search(&passages, scope, forbidden_secrets),
                image: None,
            })
        }
        // Any variant mismatch between request and host response fails closed.
        _ => Err(BrokerError::ScopeLeakageDetected),
    }
}

/// Maximum characters emitted for each note summary inside `get_item`.
const MAX_NOTE_SUMMARY_CHARS: usize = 4_000;
/// Maximum number of extra metadata fields emitted inside `get_item.fields`.
const MAX_EXTRA_METADATA_FIELDS: usize = 100;
/// Maximum characters emitted for a single extra metadata field value.
const MAX_EXTRA_METADATA_VALUE_CHARS: usize = 16_384;

fn clip_to_chars(s: &str, max_chars: usize) -> (String, u64, bool) {
    let total = s.chars().count() as u64;
    if total <= max_chars as u64 {
        (s.to_owned(), total, false)
    } else {
        (s.chars().take(max_chars).collect(), total, true)
    }
}

fn verify_expected_item(
    expected: &ResourceTarget,
    actual_lib: &crate::scope::LibraryId,
    actual_key: &ItemKey,
    item_type: &str,
    scope: &SessionScope,
) -> Result<(), BrokerError> {
    let allowed =
        scope.allows_item(actual_key) || (item_type == "note" && scope.allows_note(actual_key));
    if *actual_lib != scope.library_id || !allowed {
        return Err(BrokerError::ScopeLeakageDetected);
    }
    match expected {
        ResourceTarget::Item {
            library_id,
            item_key,
        } if library_id == actual_lib && item_key == actual_key => Ok(()),
        _ => Err(BrokerError::ScopeLeakageDetected),
    }
}

fn verify_expected_attachment(
    expected: &ResourceTarget,
    actual_lib: &crate::scope::LibraryId,
    actual_key: &AttachmentKey,
    actual_parent: Option<&ItemKey>,
    scope: &SessionScope,
) -> Result<(), BrokerError> {
    scope
        .check_attachment(*actual_lib, actual_key, actual_parent)
        .map_err(|_| BrokerError::ScopeLeakageDetected)?;
    match expected {
        ResourceTarget::Attachment {
            library_id,
            attachment_key,
            ..
        } if library_id == actual_lib && attachment_key == actual_key => Ok(()),
        _ => Err(BrokerError::ScopeLeakageDetected),
    }
}

fn verify_fulltext_target(
    expected: &ResourceTarget,
    ft: &FulltextProjection,
    scope: &SessionScope,
) -> Result<(), BrokerError> {
    if ft.library_id != scope.library_id || ft.target.library_id() != scope.library_id {
        return Err(BrokerError::ScopeLeakageDetected);
    }
    match &ft.target {
        ResourceTarget::Item {
            library_id,
            item_key,
        } => scope
            .check_item_or_note(*library_id, item_key)
            .map_err(|_| BrokerError::ScopeLeakageDetected)?,
        ResourceTarget::Attachment { .. } => scope
            .check_target(&ft.target)
            .map_err(|_| BrokerError::ScopeLeakageDetected)?,
    }
    if &ft.target != expected {
        return Err(BrokerError::ScopeLeakageDetected);
    }
    Ok(())
}

fn project_item(
    item: &ItemProjection,
    scope: &SessionScope,
    forbidden_secrets: &[String],
) -> Value {
    let creators: Vec<Value> = item
        .creators
        .iter()
        .map(|c: &CreatorProjection| {
            json!({
                "creatorType": scrub_text(&c.creator_type, forbidden_secrets),
                "firstName": scrub_opt_text(&c.first_name, forbidden_secrets),
                "lastName": scrub_opt_text(&c.last_name, forbidden_secrets),
                "name": scrub_opt_text(&c.name, forbidden_secrets),
            })
        })
        .collect();
    let tags: Vec<String> = item
        .tags
        .iter()
        .map(|t| scrub_text(t, forbidden_secrets))
        .collect();
    // Filter sibling attachments & notes strictly to the session's allowlists.
    let attachments: Vec<Value> = item
        .attachments
        .iter()
        .filter(|a| {
            scope
                .check_attachment(a.library_id, &a.key, Some(&item.key))
                .is_ok()
        })
        .map(|a| project_attachment(a, forbidden_secrets))
        .collect();
    let notes: Vec<Value> = item
        .notes
        .iter()
        .filter(|n: &&NoteSummaryProjection| {
            n.library_id == scope.library_id
                && (scope.allows_note(&n.key) || scope.allows_item(&n.key))
        })
        .map(|n| {
            let (clipped, clipped_total, was_clipped) =
                clip_to_chars(&n.text, MAX_NOTE_SUMMARY_CHARS);
            let total_chars = n.total_chars.max(clipped_total);
            let truncated = n.truncated || was_clipped || total_chars > clipped.chars().count() as u64;
            json!({
                "libraryId": n.library_id.get(),
                "key": n.key.as_str(),
                "title": scrub_opt_text(&n.title, forbidden_secrets),
                "text": scrub_text(&clipped, forbidden_secrets),
                "totalChars": total_chars,
                "truncated": truncated,
            })
        })
        .collect();

    let mut fields_map = serde_json::Map::new();
    for (k, v) in item.fields.iter().take(MAX_EXTRA_METADATA_FIELDS) {
        if is_forbidden_input_key(k) || v.trim().is_empty() || looks_like_local_path_or_file_uri(v) {
            continue;
        }
        let (bounded, _, _) = clip_to_chars(v, MAX_EXTRA_METADATA_VALUE_CHARS);
        let scrubbed = scrub_text(&bounded, forbidden_secrets);
        if !scrubbed.trim().is_empty() {
            fields_map.insert(k.clone(), Value::String(scrubbed));
        }
    }
    if !item.collections.is_empty() {
        let cols: Vec<Value> = item
            .collections
            .iter()
            .filter(|c| !c.trim().is_empty() && !looks_like_local_path_or_file_uri(c))
            .map(|c| Value::String(scrub_text(c, forbidden_secrets)))
            .collect();
        if !cols.is_empty() {
            fields_map.insert("collections".to_owned(), Value::Array(cols));
        }
    }

    json!({
        "libraryId": item.library_id.get(),
        "key": item.key.as_str(),
        "itemType": scrub_text(&item.item_type, forbidden_secrets),
        "title": scrub_opt_text(&item.title, forbidden_secrets),
        "creators": creators,
        "date": scrub_opt_text(&item.date, forbidden_secrets),
        "publicationTitle": scrub_opt_text(&item.publication_title, forbidden_secrets),
        "doi": scrub_opt_text(&item.doi, forbidden_secrets),
        "abstractNote": scrub_opt_text(&item.abstract_note, forbidden_secrets),
        "url": scrub_http_url(&item.url, forbidden_secrets),
        "tags": tags,
        "fields": Value::Object(fields_map),
        "attachments": attachments,
        "notes": notes,
        "version": item.version,
    })
}

fn project_attachment(att: &AttachmentSummaryProjection, forbidden_secrets: &[String]) -> Value {
    json!({
        "libraryId": att.library_id.get(),
        "key": att.key.as_str(),
        "title": scrub_opt_text(&att.title, forbidden_secrets),
        "contentType": scrub_opt_text(&att.content_type, forbidden_secrets),
        "hasFile": att.has_file,
        "hasText": att.has_text,
        "annotationCount": att.annotation_count,
    })
}

fn project_fulltext(ft: &FulltextProjection, forbidden_secrets: &[String]) -> Value {
    json!({
        "libraryId": ft.library_id.get(),
        "target": ft.target,
        "text": scrub_text(&ft.text, forbidden_secrets),
        "totalChars": ft.total_chars,
        "offset": ft.offset,
        "nextOffset": ft.next_offset,
    })
}

fn project_annotations(
    anns: &AnnotationsProjection,
    scope: &SessionScope,
    forbidden_secrets: &[String],
) -> Value {
    let rows: Vec<Value> = anns
        .annotations
        .iter()
        .filter(|a: &&AnnotationProjection| {
            if a.library_id != scope.library_id {
                return false;
            }
            if scope
                .check_attachment(a.library_id, &a.attachment_key, a.parent_item_key.as_ref())
                .is_err()
            {
                return false;
            }
            if let Some(ref parent) = a.parent_item_key
                && !scope.allowed_items.is_empty()
                && !scope.allowed_items.contains(parent)
            {
                return false;
            }
            true
        })
        .map(|a| {
            let mut obj = json!({
                "libraryId": a.library_id.get(),
                "annotationId": scrub_text(&a.annotation_id, forbidden_secrets),
                "attachmentKey": a.attachment_key.as_str(),
                "annotationType": scrub_text(&a.annotation_type, forbidden_secrets),
                "text": scrub_opt_text(&a.text, forbidden_secrets),
                "comment": scrub_opt_text(&a.comment, forbidden_secrets),
                "pageLabel": scrub_opt_text(&a.page_label, forbidden_secrets),
                "color": scrub_opt_text(&a.color, forbidden_secrets),
            });
            if let Some(ev) = validated_evidence(&a.evidence, scope)
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("evidence".to_owned(), Value::String(ev));
            }
            obj
        })
        .collect();

    json!({
        "libraryId": anns.library_id.get(),
        "annotations": rows,
        "returnedCount": rows.len(),
    })
}

fn validated_evidence(raw: &Option<String>, scope: &SessionScope) -> Option<String> {
    let ev = CitationRef::parse(raw.as_deref()?).ok()?;
    if !scope.contains_any_key(ev.key.as_str()) {
        return None;
    }
    Some(ev.format_ref())
}

fn project_paper_line(
    line: &PaperLineProjection,
    scope: &SessionScope,
    forbidden_secrets: &[String],
) -> Value {
    let mut obj = json!({
        "line": line.line,
        "page": line.page,
        "pageLabel": scrub_text(&line.page_label, forbidden_secrets),
        "kind": scrub_text(&line.kind, forbidden_secrets),
        "section": scrub_opt_text(&line.section, forbidden_secrets),
        "text": scrub_text(&line.text, forbidden_secrets),
        "numbered": format!("{}| {}", line.line, scrub_text(&line.text, forbidden_secrets)),
    });
    if let Some(ev) = validated_evidence(&line.citation, scope)
        && let Some(map) = obj.as_object_mut()
    {
        map.insert("citation".to_owned(), Value::String(ev));
    }
    obj
}

fn project_paper_read(
    paper: &PaperReadProjection,
    scope: &SessionScope,
    forbidden_secrets: &[String],
) -> Value {
    let sections: Vec<Value> = paper
        .sections
        .iter()
        .map(|s: &PaperSectionProjection| {
            json!({
                "level": s.level,
                "title": scrub_text(&s.title, forbidden_secrets),
                "startLine": s.start_line,
                "endLine": s.end_line,
                "page": s.page,
                "pageLabel": scrub_text(&s.page_label, forbidden_secrets),
            })
        })
        .collect();
    let figures: Vec<Value> = paper
        .figures
        .iter()
        .map(|f: &PaperFigureSummaryProjection| {
            let mut obj = json!({
                "label": scrub_text(&f.label, forbidden_secrets),
                "canonicalKey": scrub_text(&f.canonical_key, forbidden_secrets),
                "kind": scrub_text(&f.kind, forbidden_secrets),
                "page": f.page,
                "pageLabel": scrub_text(&f.page_label, forbidden_secrets),
                "line": f.line,
                "caption": scrub_text(&f.caption, forbidden_secrets),
            });
            if let Some(ev) = validated_evidence(&f.citation, scope)
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("citation".to_owned(), Value::String(ev));
            }
            obj
        })
        .collect();
    let abstract_lines: Vec<Value> = paper
        .abstract_lines
        .iter()
        .take(MAX_PAPER_LINES as usize)
        .map(|l| project_paper_line(l, scope, forbidden_secrets))
        .collect();

    // Enforce hard broker-side line and character caps.
    let mut lines_out = Vec::new();
    let mut used_chars = 0usize;
    let mut truncated = paper.truncated;
    let mut next_from_line = paper.next_from_line;
    for l in &paper.lines {
        if lines_out.len() >= MAX_PAPER_LINES as usize {
            truncated = true;
            next_from_line.get_or_insert(l.line);
            break;
        }
        let line_len = l.text.len().saturating_add(16);
        if !lines_out.is_empty() && used_chars.saturating_add(line_len) > MAX_PAPER_CHARS {
            truncated = true;
            next_from_line.get_or_insert(l.line);
            break;
        }
        used_chars = used_chars.saturating_add(line_len);
        lines_out.push(project_paper_line(l, scope, forbidden_secrets));
    }

    let formatted = paper
        .lines
        .iter()
        .take(lines_out.len())
        .map(|l| format!("{}| {}", l.line, scrub_text(&l.text, forbidden_secrets)))
        .collect::<Vec<_>>()
        .join("\n");

    let mut obj = json!({
        "libraryId": paper.library_id.get(),
        "attachmentKey": paper.attachment_key.as_str(),
        "totalLines": paper.total_lines,
        "needsOcr": paper.needs_ocr,
        "notice": scrub_opt_text(&paper.notice, forbidden_secrets),
        "sections": sections,
        "figures": figures,
        "abstractLines": abstract_lines,
        "lines": lines_out,
        "formattedText": formatted,
        "fromLine": paper.from_line,
        "toLine": paper.to_line,
        "nextFromLine": next_from_line,
        "truncated": truncated,
    });
    if let Some(ev) = validated_evidence(&paper.citation, scope)
        && let Some(map) = obj.as_object_mut()
    {
        map.insert("citation".to_owned(), Value::String(ev));
    }
    obj
}

fn project_paper_find(
    found: &PaperFindProjection,
    scope: &SessionScope,
    forbidden_secrets: &[String],
) -> Value {
    let matches: Vec<Value> = found
        .matches
        .iter()
        .take(MAX_PAPER_FIND_LIMIT as usize)
        .map(|m: &PaperFindHitProjection| {
            let clean = scrub_text(&m.text, forbidden_secrets);
            let mut obj = json!({
                "line": m.line,
                "page": m.page,
                "pageLabel": scrub_text(&m.page_label, forbidden_secrets),
                "kind": scrub_text(&m.kind, forbidden_secrets),
                "section": scrub_opt_text(&m.section, forbidden_secrets),
                "text": clean,
                "numbered": format!("{}| {clean}", m.line),
            });
            if let Some(ev) = validated_evidence(&m.citation, scope)
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("citation".to_owned(), Value::String(ev));
            }
            obj
        })
        .collect();
    json!({
        "libraryId": found.library_id.get(),
        "attachmentKey": found.attachment_key.as_str(),
        "query": scrub_text(&found.query, forbidden_secrets),
        "totalLines": found.total_lines,
        "needsOcr": found.needs_ocr,
        "notice": scrub_opt_text(&found.notice, forbidden_secrets),
        "matches": matches,
        "returnedCount": matches.len(),
    })
}

fn project_paper_figure(
    fig: &PaperFigureProjection,
    mime: Option<&str>,
    scope: &SessionScope,
    forbidden_secrets: &[String],
) -> Value {
    let mut obj = json!({
        "libraryId": fig.library_id.get(),
        "attachmentKey": fig.attachment_key.as_str(),
        "label": scrub_text(&fig.label, forbidden_secrets),
        "canonicalKey": scrub_text(&fig.canonical_key, forbidden_secrets),
        "kind": scrub_text(&fig.kind, forbidden_secrets),
        "page": fig.page,
        "pageLabel": scrub_text(&fig.page_label, forbidden_secrets),
        "line": fig.line,
        "caption": scrub_text(&fig.caption, forbidden_secrets),
        "tableMarkdown": scrub_opt_text(&fig.table_markdown, forbidden_secrets),
        "mimeType": mime,
        "width": fig.width,
        "height": fig.height,
    });
    if let Some(ev) = validated_evidence(&fig.citation, scope)
        && let Some(map) = obj.as_object_mut()
    {
        map.insert("citation".to_owned(), Value::String(ev));
    }
    obj
}

fn project_passages_search(
    passages: &PassagesSearchProjection,
    scope: &SessionScope,
    forbidden_secrets: &[String],
) -> Value {
    let hits: Vec<Value> = passages
        .hits
        .iter()
        .filter(|h: &&PassageHitProjection| {
            h.library_id == scope.library_id && scope.contains_any_key(&h.key)
        })
        .map(|h| {
            let mut obj = json!({
                "libraryId": h.library_id.get(),
                "key": h.key,
                "attachmentKey": h.attachment_key,
                "title": scrub_opt_text(&h.title, forbidden_secrets),
                "page": h.page,
                "section": scrub_opt_text(&h.section, forbidden_secrets),
                "passage": scrub_text(&h.passage, forbidden_secrets),
                "matchedBy": scrub_text(&h.matched_by, forbidden_secrets),
                "score": h.score,
                "hint": scrub_opt_text(&h.hint, forbidden_secrets),
            });
            if let Some(ev) = validated_evidence(&h.citation, scope)
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("citation".to_owned(), Value::String(ev));
            } else if let Some(nk) = h.note_key.as_deref()
                && (scope.is_whole_library()
                    || scope.allowed_notes.iter().any(|k| k.as_str() == nk))
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("citation".to_owned(), Value::String(format!("cite:{nk}")));
            } else if h.page == 0
                && h.note_key.is_none()
                && let Some(map) = obj.as_object_mut()
            {
                // Found in the metadata: the paper as a whole.
                map.insert("citation".to_owned(), Value::String(format!("cite:{}", h.key)));
            }
            if let Some(nk) = h.note_key.as_deref()
                && scope.contains_any_key(nk)
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("noteKey".to_owned(), Value::String(nk.to_owned()));
            }
            obj
        })
        .collect();
    json!({
        "libraryId": passages.library_id.get(),
        "query": scrub_text(&passages.query, forbidden_secrets),
        "semanticUsed": passages.semantic_used,
        "notice": scrub_opt_text(&passages.notice, forbidden_secrets),
        "hits": hits,
        "returnedCount": hits.len(),
    })
}

fn project_pdf_inspect(
    pdf: &PdfInspectProjection,
    scope: &SessionScope,
    forbidden_secrets: &[String],
) -> Value {
    let outline: Vec<Value> = pdf
        .outline
        .iter()
        .map(|entry: &PdfOutlineEntry| {
            json!({
                "title": scrub_text(&entry.title, forbidden_secrets),
                "page": entry.page,
            })
        })
        .collect();
    let mut obj = json!({
        "libraryId": pdf.library_id.get(),
        "attachmentKey": pdf.attachment_key.as_str(),
        "pageCount": pdf.page_count,
        "title": scrub_opt_text(&pdf.title, forbidden_secrets),
        "author": scrub_opt_text(&pdf.author, forbidden_secrets),
        "outline": outline,
        "page": pdf.page,
        "pageText": scrub_opt_text(&pdf.page_text, forbidden_secrets),
    });
    if let Some(ev) = validated_evidence(&pdf.evidence, scope)
        && let Some(map) = obj.as_object_mut()
    {
        map.insert("evidence".to_owned(), Value::String(ev));
    }
    obj
}

fn project_pdf_image_meta(img: &PdfPageImageProjection, mime: &str) -> Value {
    json!({
        "libraryId": img.library_id.get(),
        "attachmentKey": img.attachment_key.as_str(),
        "page": img.page,
        "mimeType": mime,
        "width": img.width,
        "height": img.height,
    })
}

fn project_search(
    search: &SearchProjection,
    scope: &SessionScope,
    forbidden_secrets: &[String],
) -> Value {
    // Filter strictly to session scope BEFORE counting. No global/unfiltered totals ever exist.
    let hits: Vec<Value> = search
        .hits
        .iter()
        .filter(|hit: &&SearchHitProjection| {
            if hit.library_id != scope.library_id {
                return false;
            }
            if scope.is_whole_library() {
                return true;
            }
            match hit.kind {
                SearchHitKind::Item => {
                    scope
                        .allowed_items
                        .iter()
                        .any(|k| k.as_str() == hit.key)
                        || scope
                            .allowed_notes
                            .iter()
                            .any(|k| k.as_str() == hit.key)
                }
                SearchHitKind::Attachment => scope
                    .allowed_attachments
                    .iter()
                    .any(|k| k.as_str() == hit.key),
            }
        })
        .map(|hit| {
            let mut obj = json!({
                "libraryId": hit.library_id.get(),
                "kind": hit.kind,
                "key": hit.key,
                "title": scrub_opt_text(&hit.title, forbidden_secrets),
                "snippet": scrub_opt_text(&hit.snippet, forbidden_secrets),
                "score": hit.score,
            });
            if let Some(ev) = validated_evidence(&hit.evidence, scope)
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("evidence".to_owned(), Value::String(ev));
            }
            if let Some(ref matched_in) = hit.matched_in
                && !matched_in.is_empty()
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("matchedIn".to_owned(), json!(matched_in));
            }
            if let Some(nk) = hit.note_key.as_deref()
                && scope.contains_any_key(nk)
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("noteKey".to_owned(), Value::String(nk.to_owned()));
            }
            obj
        })
        .collect();

    json!({
        "libraryId": search.library_id.get(),
        "hits": hits,
        "returnedCount": hits.len(),
    })
}

/// Build the standard `_meta` block marking extracted library/document content untrusted.
pub fn untrusted_meta(library_id: u64) -> Value {
    json!({
        UNTRUSTED_META_KEY: true,
        "libraryId": library_id,
    })
}
