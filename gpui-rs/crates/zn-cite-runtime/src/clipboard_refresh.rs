//! Clipboard Format & Refresh Engine for plugin-free citation formatting, renumbering,
//! style switching, and bibliography updates across plain text, rich email, web forms,
//! Notion, and Google Docs.
//!
//! Works in two modes:
//! 1. **Rich-HTML mode** (when clipboard HTML contains `#zn-cite:` anchors or scannable
//!    markers such as `[@key]` / `{Author, Year #key}`): strips any previous Zinc
//!    bibliography block, scans anchors and newly typed markers in document order,
//!    formats all clusters through `citeproc-rs`, rewrites each span with an updated
//!    `#zn-cite:` anchor while preserving surrounding HTML formatting, and appends an
//!    updated `<div data-zn-bib="1">` bibliography block.
//! 2. **Plain-text mode** (when clipboard HTML is absent or contains no citations):
//!    strips any previous plain-text Zinc bibliography block, scans `[@key]` and
//!    `{Author, Year #key}` markers, formats through `citeproc-rs`, and emits both
//!    clean plain text and rich HTML with `#zn-cite:` anchors ready for future refreshes.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use serde_json::Value;

use crate::doc_scanner::{
    LibraryIndex, ScanDocumentOptions, ScannedCitationItem, parse_markdown_clusters,
    parse_pandoc_cluster_inner, parse_scannable_cluster_inner,
};
use crate::universal_cite::{
    UniversalCiteItem, decode_zn_cite_href, wrap_citation_html_with_anchor,
};
use crate::{
    CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, CiteSessionKey,
    decode_html_entities, html_to_plain_text,
};

const ZN_BIB_START_COMMENT: &str = "<!-- zn-bib-start -->";
const ZN_BIB_END_COMMENT: &str = "<!-- zn-bib-end -->";
const PLAIN_BIB_MARKER: &str = "--- References ---";

/// Result of formatting or refreshing citations on the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardRefreshResult {
    pub plain: String,
    pub html: String,
    pub citations_found: usize,
    pub unique_items: usize,
    pub unresolved: Vec<String>,
    pub bibliography_updated: bool,
}

#[derive(Debug, Clone)]
struct CitationSpan {
    start: usize,
    end: usize,
    items: Vec<ScannedCitationItem>,
}

/// Format or refresh citations in clipboard content (rich HTML and/or plain text)
/// against `library_items` using `runtime` and `options`.
pub fn refresh_clipboard_citations(
    plain_in: &str,
    html_in: Option<&str>,
    library_items: &[Value],
    runtime: &mut CiteRuntime,
    options: &ScanDocumentOptions,
) -> Result<ClipboardRefreshResult> {
    if let Some(raw_html) = html_in
        && !raw_html.trim().is_empty()
    {
        let stripped_html = strip_existing_html_bibliography(raw_html);
        let spans = scan_html_citations(&stripped_html);
        if !spans.is_empty() {
            return refresh_rich_html(&stripped_html, spans, library_items, runtime, options);
        }
        // If HTML had no citations, check whether plain text has scannable markers;
        // otherwise return the cleaned HTML (stripping any stale bibliography if present).
        let stripped_plain = strip_existing_plain_bibliography(plain_in);
        let plain_clusters = parse_markdown_clusters(&stripped_plain);
        if plain_clusters.is_empty() {
            let had_bib = stripped_html.len() != raw_html.len();
            return Ok(ClipboardRefreshResult {
                plain: if had_bib {
                    rich_html_to_readable_plain(&stripped_html)
                } else {
                    plain_in.to_owned()
                },
                html: stripped_html,
                citations_found: 0,
                unique_items: 0,
                unresolved: Vec::new(),
                bibliography_updated: had_bib,
            });
        }
    }

    refresh_plain_text(plain_in, library_items, runtime, options)
}

struct ResolvedClusterPlan {
    cite_clusters: Vec<CiteCluster>,
    cluster_to_span_idx: Vec<usize>,
    cluster_universal_items: Vec<Vec<UniversalCiteItem>>,
    referenced_values: Vec<Value>,
    unique_items: usize,
    unresolved: Vec<String>,
}

fn resolve_spans(spans: &[CitationSpan], library_items: &[Value]) -> ResolvedClusterPlan {
    let index = LibraryIndex::build(library_items);
    let mut cite_clusters: Vec<CiteCluster> = Vec::new();
    let mut cluster_to_span_idx: Vec<usize> = Vec::new();
    let mut cluster_universal_items: Vec<Vec<UniversalCiteItem>> = Vec::new();
    let mut referenced_keys: HashSet<String> = HashSet::new();
    let mut referenced_values: Vec<Value> = Vec::new();
    let mut unresolved: Vec<String> = Vec::new();

    for (span_idx, span) in spans.iter().enumerate() {
        let mut csl_items: Vec<CiteClusterItem> = Vec::new();
        let mut universal_items: Vec<UniversalCiteItem> = Vec::new();
        let mut resolved_values: HashMap<String, Value> = HashMap::new();
        let mut span_unresolved: Vec<String> = Vec::new();

        for item in &span.items {
            if let Some(found) = index.resolve(item) {
                resolved_values
                    .entry(found.item_key.clone())
                    .or_insert_with(|| found.value.clone());
                let label = if item.locator.is_some() {
                    item.label.clone().or_else(|| Some("page".to_owned()))
                } else {
                    None
                };
                csl_items.push(CiteClusterItem {
                    id: found.item_key.clone(),
                    locator: item.locator.clone(),
                    label: label.clone(),
                    prefix: item.prefix.clone(),
                    suffix: item.suffix.clone(),
                    suppress_author: item.suppress_author,
                    author_only: false,
                });
                universal_items.push(UniversalCiteItem {
                    id: found.item_key.clone(),
                    citekey: found.preferred_citekey.clone(),
                    author: String::new(),
                    year: found.year.clone(),
                    locator: item.locator.clone(),
                    label,
                    prefix: item.prefix.clone(),
                    suffix: item.suffix.clone(),
                    suppress_author: item.suppress_author,
                    author_only: false,
                });
            } else {
                let query = item
                    .citekey
                    .clone()
                    .unwrap_or_else(|| item.raw_segment.clone());
                span_unresolved.push(query);
            }
        }

        if !csl_items.is_empty() && span_unresolved.is_empty() {
            for csl_item in &csl_items {
                if referenced_keys.insert(csl_item.id.clone())
                    && let Some(val) = resolved_values.remove(&csl_item.id)
                {
                    referenced_values.push(val);
                }
            }
            cite_clusters.push(CiteCluster {
                id: format!("clip-{}", cite_clusters.len() + 1),
                items: csl_items,
                note_index: None,
                unsorted: false,
            });
            cluster_to_span_idx.push(span_idx);
            cluster_universal_items.push(universal_items);
        } else {
            unresolved.extend(span_unresolved);
        }
    }

    ResolvedClusterPlan {
        cite_clusters,
        cluster_to_span_idx,
        cluster_universal_items,
        referenced_values,
        unique_items: referenced_keys.len(),
        unresolved,
    }
}

fn format_plan_with_runtime(
    mut plan: ResolvedClusterPlan,
    runtime: &CiteRuntime,
    options: &ScanDocumentOptions,
) -> Result<(ResolvedClusterPlan, Vec<String>, Vec<String>)> {
    if plan.cite_clusters.is_empty() {
        return Ok((plan, Vec::new(), Vec::new()));
    }

    let is_note_style = runtime
        .style_summary(&options.style_id, options.locale.as_deref())
        .map(|s| s.class == "note")
        .unwrap_or(false);
    if is_note_style {
        for (idx, cluster) in plan.cite_clusters.iter_mut().enumerate() {
            cluster.note_index = Some((idx + 1) as u32);
        }
    }

    let session_key = CiteSessionKey::new(
        "clipboard-refresh",
        &options.style_id,
        options.locale.as_deref(),
        CiteOutputFormat::Html,
    );
    let formatted = runtime.format_document_once(
        &session_key,
        CiteRuntimeEngine::CiteprocRs,
        &plan.referenced_values,
        &plan.cite_clusters,
        &[],
        options.include_bibliography,
    )?;

    let citations_html = formatted.citations.unwrap_or_default();
    let bib_entries_html: Vec<String> = if options.include_bibliography {
        formatted
            .bibliography_detail
            .as_ref()
            .map(|d| d.entries.iter().map(|e| e.html.clone()).collect())
            .filter(|v: &Vec<String>| !v.is_empty())
            .or_else(|| {
                formatted
                    .bibliography
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|b| vec![b.to_owned()])
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    Ok((plan, citations_html, bib_entries_html))
}

fn build_html_bibliography_block(entries_html: &[String]) -> String {
    let mut inner = String::from(r#"<div class="csl-bib-body">"#);
    for entry in entries_html {
        let trimmed = entry.trim();
        if !trimmed.is_empty() {
            inner.push('\n');
            inner.push_str(trimmed);
        }
    }
    inner.push_str("\n</div>");
    format!(
        r#"{ZN_BIB_START_COMMENT}<div data-zn-bib="1"><h3>References</h3>{inner}</div>{ZN_BIB_END_COMMENT}"#
    )
}

fn build_plain_bibliography_lines(entries_html: &[String]) -> String {
    entries_html
        .iter()
        .map(|h| html_to_plain_text(h))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn append_html_bibliography(body_html: &str, bib_block: &str) -> String {
    if let Some(close_body) = find_ascii_case_insensitive(body_html, "</body>") {
        let mut out = String::with_capacity(body_html.len() + bib_block.len() + 2);
        out.push_str(body_html[..close_body].trim_end());
        out.push('\n');
        out.push_str(bib_block);
        out.push('\n');
        out.push_str(&body_html[close_body..]);
        out
    } else {
        let mut out = String::with_capacity(body_html.len() + bib_block.len() + 2);
        out.push_str(body_html.trim_end());
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(bib_block);
        out
    }
}

fn refresh_rich_html(
    stripped_html: &str,
    spans: Vec<CitationSpan>,
    library_items: &[Value],
    runtime: &mut CiteRuntime,
    options: &ScanDocumentOptions,
) -> Result<ClipboardRefreshResult> {
    let citations_found = spans.len();
    let plan = resolve_spans(&spans, library_items);
    let (plan, citations_html, bib_entries_html) =
        format_plan_with_runtime(plan, runtime, options)?;

    let mut replacements: Vec<(usize, usize, String)> =
        Vec::with_capacity(plan.cluster_to_span_idx.len());
    for (cite_idx, &span_idx) in plan.cluster_to_span_idx.iter().enumerate() {
        let span = &spans[span_idx];
        let rendered_html = citations_html
            .get(cite_idx)
            .map(String::as_str)
            .unwrap_or("")
            .trim();
        if !rendered_html.is_empty() {
            let wrapped = wrap_citation_html_with_anchor(
                rendered_html,
                &plan.cluster_universal_items[cite_idx],
            );
            replacements.push((span.start, span.end, wrapped));
        }
    }
    replacements.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut body_html = stripped_html.to_owned();
    for (start, end, replacement) in replacements {
        if start <= end
            && end <= body_html.len()
            && body_html.is_char_boundary(start)
            && body_html.is_char_boundary(end)
        {
            body_html.replace_range(start..end, &replacement);
        }
    }

    let body_plain = rich_html_to_readable_plain(&body_html);
    let mut bibliography_updated = false;
    let (final_html, final_plain) = if options.include_bibliography && !bib_entries_html.is_empty()
    {
        bibliography_updated = true;
        let bib_html_block = build_html_bibliography_block(&bib_entries_html);
        let bib_plain = build_plain_bibliography_lines(&bib_entries_html);
        let combined_html = append_html_bibliography(&body_html, &bib_html_block);
        let combined_plain = if bib_plain.is_empty() {
            body_plain
        } else if body_plain.is_empty() {
            format!("{PLAIN_BIB_MARKER}\n{bib_plain}")
        } else {
            format!("{body_plain}\n\n{PLAIN_BIB_MARKER}\n{bib_plain}")
        };
        (combined_html, combined_plain)
    } else {
        (body_html, body_plain)
    };

    Ok(ClipboardRefreshResult {
        plain: final_plain,
        html: final_html,
        citations_found,
        unique_items: plan.unique_items,
        unresolved: plan.unresolved,
        bibliography_updated,
    })
}

fn refresh_plain_text(
    plain_in: &str,
    library_items: &[Value],
    runtime: &mut CiteRuntime,
    options: &ScanDocumentOptions,
) -> Result<ClipboardRefreshResult> {
    let stripped_plain = strip_existing_plain_bibliography(plain_in);
    let md_clusters = parse_markdown_clusters(&stripped_plain);
    let spans: Vec<CitationSpan> = md_clusters
        .into_iter()
        .map(|c| CitationSpan {
            start: c.start,
            end: c.end,
            items: c.items,
        })
        .collect();

    let citations_found = spans.len();
    if spans.is_empty() {
        let had_bib = stripped_plain.len() != plain_in.len();
        let html = plain_body_to_html_with_replacements(&stripped_plain, &[]);
        return Ok(ClipboardRefreshResult {
            plain: if had_bib {
                stripped_plain
            } else {
                plain_in.to_owned()
            },
            html,
            citations_found: 0,
            unique_items: 0,
            unresolved: Vec::new(),
            bibliography_updated: had_bib,
        });
    }

    let plan = resolve_spans(&spans, library_items);
    let (plan, citations_html, bib_entries_html) =
        format_plan_with_runtime(plan, runtime, options)?;

    let mut plain_replacements: Vec<(usize, usize, String)> =
        Vec::with_capacity(plan.cluster_to_span_idx.len());
    let mut html_replacements: Vec<(usize, usize, String)> =
        Vec::with_capacity(plan.cluster_to_span_idx.len());

    for (cite_idx, &span_idx) in plan.cluster_to_span_idx.iter().enumerate() {
        let span = &spans[span_idx];
        let rendered_html = citations_html
            .get(cite_idx)
            .map(String::as_str)
            .unwrap_or("")
            .trim();
        if !rendered_html.is_empty() {
            let rendered_plain = html_to_plain_text(rendered_html);
            let wrapped_html = wrap_citation_html_with_anchor(
                rendered_html,
                &plan.cluster_universal_items[cite_idx],
            );
            plain_replacements.push((span.start, span.end, rendered_plain));
            html_replacements.push((span.start, span.end, wrapped_html));
        }
    }

    // Build refreshed plain body (back-to-front replacement).
    plain_replacements.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut body_plain = stripped_plain.clone();
    for (start, end, replacement) in plain_replacements {
        if start <= end
            && end <= body_plain.len()
            && body_plain.is_char_boundary(start)
            && body_plain.is_char_boundary(end)
        {
            body_plain.replace_range(start..end, &replacement);
        }
    }

    // Build refreshed rich HTML body (forward sweep with escaped prose + anchored citations).
    html_replacements.sort_by_key(|a| a.0);
    let body_html = plain_body_to_html_with_replacements(&stripped_plain, &html_replacements);

    let mut bibliography_updated = false;
    let (final_plain, final_html) = if options.include_bibliography && !bib_entries_html.is_empty()
    {
        bibliography_updated = true;
        let bib_plain = build_plain_bibliography_lines(&bib_entries_html);
        let bib_html_block = build_html_bibliography_block(&bib_entries_html);

        let combined_plain = if bib_plain.is_empty() {
            body_plain
        } else if body_plain.trim().is_empty() {
            format!("{PLAIN_BIB_MARKER}\n{bib_plain}")
        } else {
            format!(
                "{}\n\n{PLAIN_BIB_MARKER}\n{bib_plain}",
                body_plain.trim_end()
            )
        };
        let combined_html = append_html_bibliography(&body_html, &bib_html_block);
        (combined_plain, combined_html)
    } else {
        (body_plain, body_html)
    };

    Ok(ClipboardRefreshResult {
        plain: final_plain,
        html: final_html,
        citations_found,
        unique_items: plan.unique_items,
        unresolved: plan.unresolved,
        bibliography_updated,
    })
}

// -----------------------------------------------------------------------------
// Bibliography Stripping
// -----------------------------------------------------------------------------

fn strip_existing_html_bibliography(html: &str) -> String {
    let mut current = html.to_owned();

    // 1. Strip comment-delimited Zinc bibliography blocks.
    while let Some(start) = current.find(ZN_BIB_START_COMMENT) {
        let search_from = start + ZN_BIB_START_COMMENT.len();
        if let Some(end_rel) = current[search_from..].find(ZN_BIB_END_COMMENT) {
            let end = search_from + end_rel + ZN_BIB_END_COMMENT.len();
            current.replace_range(start..end, "");
        } else {
            break;
        }
    }

    // 2. Strip any `<div data-zn-bib="1">...</div>` or `<section data-zn-bib="1">...</section>`
    //    even if the host editor stripped HTML comments on paste.
    loop {
        let Some((elem_start, elem_end)) = find_data_zn_bib_element(&current) else {
            break;
        };
        current.replace_range(elem_start..elem_end, "");
    }

    current.trim_end().to_owned()
}

fn find_data_zn_bib_element(html: &str) -> Option<(usize, usize)> {
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if html[i..].starts_with("<!--") {
                if let Some(end_rel) = html[i + 4..].find("-->") {
                    i += 4 + end_rel + 3;
                    continue;
                }
                break;
            }
            let Some(gt) = find_html_tag_end(html, i) else {
                break;
            };
            let tag = &html[i..=gt];
            let lower_tag = tag.to_ascii_lowercase();
            let tag_name = if lower_tag.starts_with("<div")
                && is_html_tag_boundary(bytes.get(i + 4).copied())
            {
                Some("div")
            } else if lower_tag.starts_with("<section")
                && is_html_tag_boundary(bytes.get(i + 8).copied())
            {
                Some("section")
            } else {
                None
            };
            if let Some(name) = tag_name
                && has_data_zn_bib_attr(tag)
            {
                let end = find_balanced_html_element_end(html, i, name).unwrap_or(gt + 1);
                return Some((i, end));
            }
            i = gt + 1;
            continue;
        }
        let ch_len = html[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    None
}

fn has_data_zn_bib_attr(tag: &str) -> bool {
    extract_html_attr_ci(tag, "data-zn-bib")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn find_balanced_html_element_end(html: &str, start: usize, tag_name: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = start;
    let mut depth = 0usize;

    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if html[i..].starts_with("<!--") {
            if let Some(end_rel) = html[i + 4..].find("-->") {
                i += 4 + end_rel + 3;
                continue;
            }
            return None;
        }
        let gt = find_html_tag_end(html, i)?;
        let tag_inner = html[i + 1..gt].trim();
        let is_self_closing = tag_inner.ends_with('/');
        if let Some(after_slash) = tag_inner.strip_prefix('/') {
            let name = after_slash
                .trim_start()
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            if name.eq_ignore_ascii_case(tag_name) {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(gt + 1);
                }
            }
        } else {
            let name = tag_inner
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            if name.eq_ignore_ascii_case(tag_name) && !is_self_closing {
                depth += 1;
            }
        }
        i = gt + 1;
    }
    None
}

fn strip_existing_plain_bibliography(plain: &str) -> String {
    let mut current = plain.to_owned();
    while let Some(start) = current.find(ZN_BIB_START_COMMENT) {
        let search_from = start + ZN_BIB_START_COMMENT.len();
        if let Some(end_rel) = current[search_from..].find(ZN_BIB_END_COMMENT) {
            let end = search_from + end_rel + ZN_BIB_END_COMMENT.len();
            current.replace_range(start..end, "");
        } else {
            break;
        }
    }

    // Strip trailing `--- References ---` section appended by a prior plain-text refresh.
    for needle in [
        "\r\n\r\n--- References ---\r\n",
        "\n\n--- References ---\n",
        "\r\n--- References ---\r\n",
        "\n--- References ---\n",
    ] {
        if let Some(idx) = current.rfind(needle) {
            return current[..idx].to_owned();
        }
    }
    if current.starts_with("--- References ---\n") || current.starts_with("--- References ---\r\n")
    {
        return String::new();
    }
    current
}

// -----------------------------------------------------------------------------
// HTML Citation Scanner (Anchors + Inline Scannable Markers)
// -----------------------------------------------------------------------------

fn is_html_tag_boundary(next: Option<u8>) -> bool {
    matches!(
        next,
        None | Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')
    )
}

fn find_html_tag_end(html: &str, open_lt: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut i = open_lt + 1;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.len() > h.len() {
        return None;
    }
    for i in 0..=h.len() - n.len() {
        if h[i..i + n.len()].eq_ignore_ascii_case(n) {
            return Some(i);
        }
    }
    None
}

fn extract_html_attr_ci(tag: &str, target_attr: &str) -> Option<String> {
    // Strip leading `<name` and trailing `>` / `/>`.
    let inner = tag
        .strip_prefix('<')?
        .strip_suffix('>')?
        .trim_end_matches('/')
        .trim();
    let after_name_idx = inner
        .find(|c: char| c.is_whitespace())
        .unwrap_or(inner.len());
    let attrs = &inner[after_name_idx..];
    let bytes = attrs.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let val_raw = if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                let val = &attrs[val_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                val
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                &attrs[val_start..i]
            };
            if name.eq_ignore_ascii_case(target_attr) {
                return Some(decode_html_entities(val_raw));
            }
        }
    }
    None
}

fn universal_to_scanned_items(items: &[UniversalCiteItem]) -> Vec<ScannedCitationItem> {
    items
        .iter()
        .map(|it| {
            let key = if !it.id.trim().is_empty() {
                it.id.trim().to_owned()
            } else {
                it.effective_citekey().to_owned()
            };
            ScannedCitationItem {
                citekey: if key.is_empty() { None } else { Some(key) },
                author_hint: if it.author.trim().is_empty() {
                    None
                } else {
                    Some(it.author.trim().to_owned())
                },
                year_hint: if it.year.trim().is_empty() {
                    None
                } else {
                    Some(it.year.trim().to_owned())
                },
                locator: it.locator.clone(),
                label: it.label.clone(),
                prefix: it.prefix.clone(),
                suffix: it.suffix.clone(),
                suppress_author: it.suppress_author,
                raw_segment: it.effective_citekey().to_owned(),
            }
        })
        .collect()
}

fn scan_html_citations(html: &str) -> Vec<CitationSpan> {
    let mut spans = Vec::new();
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] == b'<' {
            // Skip HTML comments.
            if html[i..].starts_with("<!--") {
                if let Some(end_rel) = html[i + 4..].find("-->") {
                    i += 4 + end_rel + 3;
                    continue;
                }
                break;
            }
            let Some(gt) = find_html_tag_end(html, i) else {
                break;
            };
            let tag = &html[i..=gt];
            let tag_inner = html[i + 1..gt].trim();
            let is_close = tag_inner.starts_with('/');
            let is_self_closing = tag_inner.ends_with('/');
            let name = tag_inner
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("");

            // Skip raw/code containers so code examples aren't treated as citations.
            if !is_close
                && !is_self_closing
                && (name.eq_ignore_ascii_case("script")
                    || name.eq_ignore_ascii_case("style")
                    || name.eq_ignore_ascii_case("code")
                    || name.eq_ignore_ascii_case("pre"))
            {
                if let Some(end) = find_balanced_html_element_end(html, i, name) {
                    i = end;
                    continue;
                }
            }

            // Detect `<a ... href="...#zn-cite:...">...</a>`.
            if !is_close
                && !is_self_closing
                && name.eq_ignore_ascii_case("a")
                && let Some(href) = extract_html_attr_ci(tag, "href")
                && let Some(u_items) = decode_zn_cite_href(&href)
                && let Some(a_end) = find_balanced_html_element_end(html, i, "a")
            {
                spans.push(CitationSpan {
                    start: i,
                    end: a_end,
                    items: universal_to_scanned_items(&u_items),
                });
                i = a_end;
                continue;
            }

            i = gt + 1;
            continue;
        }

        // Plain text node up to next `<`.
        let text_start = i;
        while i < len && bytes[i] != b'<' {
            let ch_len = html[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
        }
        scan_inline_markers_in_html_text(&html[text_start..i], text_start, &mut spans);
    }

    spans
}

fn scan_inline_markers_in_html_text(text: &str, base_offset: usize, out: &mut Vec<CitationSpan>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] == b'[' {
            if let Some(close_rel) = find_inline_closing_delim(&text[i + 1..], b'[', b']') {
                let close = i + 1 + close_rel;
                let followed_by_paren = close + 1 < len && bytes[close + 1] == b'(';
                if !followed_by_paren {
                    let decoded_inner = decode_html_entities(&text[i + 1..close]);
                    if let Some(items) = parse_pandoc_cluster_inner(&decoded_inner) {
                        out.push(CitationSpan {
                            start: base_offset + i,
                            end: base_offset + close + 1,
                            items,
                        });
                        i = close + 1;
                        continue;
                    }
                }
            }
            i += 1;
            continue;
        }

        if bytes[i] == b'{' {
            if i + 1 < len && bytes[i + 1] == b'{' {
                if let Some(end_rel) = text[i + 2..].find("}}") {
                    i += 2 + end_rel + 2;
                    continue;
                }
                i += 2;
                continue;
            }
            if let Some(close_rel) = find_inline_closing_delim(&text[i + 1..], b'{', b'}') {
                let close = i + 1 + close_rel;
                let decoded_inner = decode_html_entities(&text[i + 1..close]);
                if let Some(items) = parse_scannable_cluster_inner(&decoded_inner) {
                    out.push(CitationSpan {
                        start: base_offset + i,
                        end: base_offset + close + 1,
                        items,
                    });
                    i = close + 1;
                    continue;
                }
            }
            i += 1;
            continue;
        }

        let ch_len = text[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
}

fn find_inline_closing_delim(slice: &str, open: u8, close: u8) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            return None;
        }
        if b == open {
            depth += 1;
        } else if b == close {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        }
        i += 1;
    }
    None
}

// -----------------------------------------------------------------------------
// Plain <-> HTML Conversion Helpers
// -----------------------------------------------------------------------------

fn escape_html_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn plain_body_to_html_with_replacements(
    plain: &str,
    sorted_replacements: &[(usize, usize, String)],
) -> String {
    // Emit raw text with inline citation anchor HTML at each replacement offset, splitting
    // paragraphs on blank lines (`\n\n`) and converting single line breaks to `<br/>`.
    let mut out = String::with_capacity(plain.len() + sorted_replacements.len() * 64 + 16);
    let mut in_paragraph = false;
    let mut pos = 0usize;
    let mut rep_idx = 0usize;

    fn open_p(buf: &mut String, active: &mut bool) {
        if !*active {
            buf.push_str("<p>");
            *active = true;
        }
    }
    fn close_p(buf: &mut String, active: &mut bool) {
        if *active {
            buf.push_str("</p>");
            *active = false;
        }
    }
    fn emit_plain_chunk(chunk: &str, buf: &mut String, active: &mut bool) {
        let normalized = chunk.replace("\r\n", "\n");
        let bytes = normalized.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\n' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    close_p(buf, active);
                    while i < bytes.len() && bytes[i] == b'\n' {
                        i += 1;
                    }
                    if i < bytes.len() {
                        buf.push('\n');
                    }
                } else {
                    open_p(buf, active);
                    buf.push_str("<br/>");
                    i += 1;
                }
                continue;
            }
            open_p(buf, active);
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                let ch_len = normalized[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
            }
            buf.push_str(&escape_html_text(&normalized[start..i]));
        }
    }

    while rep_idx < sorted_replacements.len() {
        let (start, end, ref anchor_html) = sorted_replacements[rep_idx];
        if start >= pos
            && end <= plain.len()
            && plain.is_char_boundary(start)
            && plain.is_char_boundary(end)
        {
            if start > pos {
                emit_plain_chunk(&plain[pos..start], &mut out, &mut in_paragraph);
            }
            open_p(&mut out, &mut in_paragraph);
            out.push_str(anchor_html);
            pos = end;
        }
        rep_idx += 1;
    }

    if pos < plain.len() {
        emit_plain_chunk(&plain[pos..], &mut out, &mut in_paragraph);
    }
    close_p(&mut out, &mut in_paragraph);
    out
}

fn rich_html_to_readable_plain(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] == b'<' {
            if html[i..].starts_with("<!--") {
                if let Some(end_rel) = html[i + 4..].find("-->") {
                    i += 4 + end_rel + 3;
                    continue;
                }
                break;
            }
            let Some(gt) = find_html_tag_end(html, i) else {
                break;
            };
            let tag_inner = html[i + 1..gt].trim();
            let is_close = tag_inner.starts_with('/');
            let name = tag_inner
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();

            match (name.as_str(), is_close) {
                ("br", false) => out.push('\n'),
                ("p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "section", true) => {
                    if !out.ends_with("\n\n") && !out.is_empty() {
                        if out.ends_with('\n') {
                            out.push('\n');
                        } else {
                            out.push_str("\n\n");
                        }
                    }
                }
                ("div" | "li" | "tr", true) => {
                    if !out.ends_with('\n') && !out.is_empty() {
                        out.push('\n');
                    }
                }
                _ => {}
            }
            i = gt + 1;
            continue;
        }

        let start = i;
        while i < len && bytes[i] != b'<' {
            let ch_len = html[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
        }
        let decoded = decode_html_entities(&html[start..i]);
        // Collapse raw HTML source newlines between block tags so paragraphs stay clean.
        if decoded.trim().is_empty() && decoded.contains('\n') {
            continue;
        }
        out.push_str(&decoded);
    }

    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_library() -> Vec<Value> {
        vec![
            json!({
                "key": "SMITH20",
                "citationKey": "smith2020",
                "itemType": "journalArticle",
                "title": "Hepatic surgery outcomes",
                "creators": [
                    { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }
                ],
                "publicationTitle": "The Lancet",
                "volume": "395",
                "pages": "100-110",
                "date": "2020"
            }),
            json!({
                "key": "JONES21",
                "citationKey": "jones2021",
                "itemType": "book",
                "title": "Clinical Trial Design",
                "creators": [
                    { "creatorType": "author", "firstName": "Alan", "lastName": "Jones" }
                ],
                "publisher": "Oxford University Press",
                "date": "2021"
            }),
            json!({
                "key": "GARCIA24",
                "citationKey": "garcia2024",
                "itemType": "journalArticle",
                "title": "Biomarkers in transplantation",
                "creators": [
                    { "creatorType": "author", "firstName": "Maria", "lastName": "Garcia" }
                ],
                "publicationTitle": "Nature Medicine",
                "volume": "30",
                "pages": "50-60",
                "date": "2024"
            }),
        ]
    }

    #[test]
    fn plain_text_email_formatting_with_multiple_markers_and_bibliography() {
        let mut rt = CiteRuntime::new();
        let lib = sample_library();
        let plain_in = "Hi team,\n\nSee the trial results [@smith2020, p. 102] and methods {Jones, 2021 #jones2021}. Unknown [@missing].";
        let opts = ScanDocumentOptions {
            style_id: "apa".into(),
            locale: Some("en-US".into()),
            kind: None,
            include_bibliography: true,
        };

        let res = refresh_clipboard_citations(plain_in, None, &lib, &mut rt, &opts)
            .expect("plain clipboard refresh");

        assert_eq!(res.citations_found, 3);
        assert_eq!(res.unique_items, 2);
        assert_eq!(res.unresolved, vec!["missing".to_owned()]);
        assert!(res.bibliography_updated);

        // Plain output has clean citations, preserved unknown marker, and bibliography.
        assert!(
            res.plain.contains("Smith, 2020, p. 102"),
            "plain: {}",
            res.plain
        );
        assert!(res.plain.contains("Jones, 2021"), "plain: {}", res.plain);
        assert!(res.plain.contains("[@missing]"), "plain: {}", res.plain);
        assert!(
            res.plain.contains("--- References ---"),
            "plain: {}",
            res.plain
        );
        assert!(
            res.plain.contains("Hepatic surgery outcomes"),
            "plain: {}",
            res.plain
        );
        assert!(
            res.plain.contains("Clinical Trial Design"),
            "plain: {}",
            res.plain
        );
        assert!(!res.plain.contains("#zn-cite:"), "plain must stay clean");

        // Rich HTML output embeds #zn-cite: anchors and data-zn-bib="1" wrapper.
        assert!(
            res.html.contains("#zn-cite:v1:smith2020"),
            "html: {}",
            res.html
        );
        assert!(
            res.html.contains("#zn-cite:v1:jones2021"),
            "html: {}",
            res.html
        );
        assert!(
            res.html.contains(r#"data-zn-bib="1""#),
            "html: {}",
            res.html
        );
        assert!(
            res.html.contains("<!-- zn-bib-start -->"),
            "html: {}",
            res.html
        );
    }

    #[test]
    fn rich_html_round_trip_reorder_add_marker_switch_apa_to_vancouver() {
        let mut rt = CiteRuntime::new();
        let lib = sample_library();

        // Step 1: Initial format in APA from rich HTML with bold formatting.
        let initial_html = "<p><b>First finding:</b> outcomes improved [@smith2020].</p>\n<p><b>Second finding:</b> methods scaled [@jones2021].</p>";
        let apa_opts = ScanDocumentOptions {
            style_id: "apa".into(),
            locale: Some("en-US".into()),
            kind: None,
            include_bibliography: true,
        };
        let apa_res = refresh_clipboard_citations("", Some(initial_html), &lib, &mut rt, &apa_opts)
            .expect("initial APA refresh");

        assert_eq!(apa_res.citations_found, 2);
        assert_eq!(apa_res.unique_items, 2);
        assert!(apa_res.unresolved.is_empty());
        assert!(apa_res.bibliography_updated);
        assert!(
            apa_res.html.contains("<b>First finding:</b>"),
            "{}",
            apa_res.html
        );
        assert!(apa_res.html.contains("Smith, 2020"), "{}", apa_res.html);
        assert!(apa_res.html.contains("Jones, 2021"), "{}", apa_res.html);

        // Step 2: Reorder the two paragraphs, add a 3rd newly typed marker [@garcia2024],
        // and keep the old APA bibliography block in the clipboard HTML.
        let (body_only, bib_only) = apa_res
            .html
            .split_once(ZN_BIB_START_COMMENT)
            .expect("bib start comment");
        let paragraphs: Vec<&str> = body_only
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("<p>"))
            .collect();
        assert_eq!(paragraphs.len(), 2, "paragraphs: {paragraphs:#?}");

        let edited_html = format!(
            "{}\n<p><b>New third finding:</b> biomarkers [@garcia2024].</p>\n{}\n{ZN_BIB_START_COMMENT}{bib_only}",
            paragraphs[1], paragraphs[0]
        );

        // Step 3: Refresh in Vancouver — expect exact renumbering (1), (2), (3),
        // no duplicate bibliography, and preserved <b>...</b> markup.
        let vancouver_opts = ScanDocumentOptions {
            style_id: "vancouver".into(),
            locale: Some("en-US".into()),
            kind: None,
            include_bibliography: true,
        };
        let van_res =
            refresh_clipboard_citations("", Some(&edited_html), &lib, &mut rt, &vancouver_opts)
                .expect("vancouver refresh");

        assert_eq!(van_res.citations_found, 3);
        assert_eq!(van_res.unique_items, 3);
        assert!(van_res.unresolved.is_empty());
        assert!(van_res.bibliography_updated);

        // Surrounding bold formatting preserved.
        assert!(
            van_res.html.contains("<b>Second finding:</b>"),
            "{}",
            van_res.html
        );
        assert!(
            van_res.html.contains("<b>New third finding:</b>"),
            "{}",
            van_res.html
        );
        assert!(
            van_res.html.contains("<b>First finding:</b>"),
            "{}",
            van_res.html
        );

        // Exactly one bibliography wrapper (no duplication!).
        assert_eq!(
            van_res.html.matches(ZN_BIB_START_COMMENT).count(),
            1,
            "must not duplicate bibliography: {}",
            van_res.html
        );
        assert_eq!(
            van_res.html.matches(r#"data-zn-bib="1""#).count(),
            1,
            "must not duplicate data-zn-bib div: {}",
            van_res.html
        );

        // Vancouver numbering follows the NEW paragraph order: Jones=(1), Garcia=(2), Smith=(3).
        let pos_1 = van_res.plain.find("(1)").expect("citation (1)");
        let pos_2 = van_res.plain.find("(2)").expect("citation (2)");
        let pos_3 = van_res.plain.find("(3)").expect("citation (3)");
        assert!(pos_1 < pos_2 && pos_2 < pos_3, "plain: {}", van_res.plain);

        // In the Vancouver bibliography, Jones (1) appears before Garcia (2) before Smith (3).
        let bib_start = van_res.plain.find(PLAIN_BIB_MARKER).expect("plain bib");
        let bib_section = &van_res.plain[bib_start..];
        let j_pos = bib_section
            .find("Clinical Trial Design")
            .expect("Jones in bib");
        let g_pos = bib_section
            .find("Biomarkers in transplantation")
            .expect("Garcia in bib");
        let s_pos = bib_section
            .find("Hepatic surgery outcomes")
            .expect("Smith in bib");
        assert!(
            j_pos < g_pos && g_pos < s_pos,
            "expected bibliography order Jones -> Garcia -> Smith:\n{bib_section}"
        );
    }

    #[test]
    fn strips_data_zn_bib_div_even_when_html_comments_were_removed_by_editor() {
        let mut rt = CiteRuntime::new();
        let lib = sample_library();
        let html = r#"<p>Claim <a href="https://docs.google.com/doc#zn-cite:v1:smith2020" style="color:inherit;text-decoration:none;">(Smith, 2020)</a>.</p><div data-zn-bib="1"><h3>References</h3><div class="csl-bib-body"><div class="csl-entry">Old entry</div></div></div>"#;
        let opts = ScanDocumentOptions {
            style_id: "ieee".into(),
            locale: Some("en-US".into()),
            kind: None,
            include_bibliography: true,
        };

        let res = refresh_clipboard_citations("", Some(html), &lib, &mut rt, &opts)
            .expect("refresh after comment stripping");
        assert_eq!(res.citations_found, 1);
        assert!(
            !res.html.contains("Old entry"),
            "old bib must be stripped: {}",
            res.html
        );
        assert_eq!(res.html.matches(r#"data-zn-bib="1""#).count(), 1);
        assert!(
            res.plain.contains("[1]"),
            "expected IEEE [1]: {}",
            res.plain
        );
    }
}
