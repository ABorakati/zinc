//! Native surgical `.docx` (OOXML) and `.odt` (OpenDocument Text) Document Citation Scanner.
//!
//! Scans Word (`.docx`) and LibreOffice (`.odt`) documents for both scannable citation markers
//! (`[@citekey]`, `{Author, Year #key}`), previously formatted Zinc citations (`.docx`
//! `<w:sdt>` Content Controls tagged `zn-cite:...`, `.odt` `<text:bookmark-start>` spans named
//! `zn-cite:...`) and pasted rich citations (links, see [`links`]), formats all clusters in
//! document order through `citeproc-rs`, and writes a clean output archive while:
//! - copying every untouched ZIP entry (`word/comments.xml`, `word/styles.xml`, `word/media/*`,
//!   `styles.xml`, `Pictures/*`, `mimetype`, etc.) byte-for-byte;
//! - skipping Track Changes deletions (`<w:del>` in `.docx`, `<text:tracked-changes>` in `.odt`);
//! - coalescing markers split across adjacent Word `<w:r><w:t>` runs (even across `<w:proofErr/>`)
//!   or ODT `<text:span>` runs;
//! - preserving figures, tables, equations, comments, headers/footers, and `<w:sectPr>`;
//! - replacing the Zinc bibliography block (`zn-bibliography` SDT or ODT `<text:section>`) in-place
//!   on subsequent re-scans after paragraph reordering or style switches.
//!
//! A document whose only citations are pasted links gets no reference list of its own: the writer
//! pastes one where it belongs, and nothing in a saved document tells a pasted list apart.

mod links;

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read as _, Write as _};

use anyhow::{Context as _, Result, anyhow};
use links::{DocxLink, LinkTarget, NoteKind, OdtLink, OdtStyles};
use serde_json::Value;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::doc_scanner::{
    LibraryIndex, ScanDocumentKind, ScanDocumentOptions, ScanDocumentResult, ScanPreviewResult,
    ScanPreviewRow, ScannedCitationItem, UnmatchedMarker, parse_pandoc_cluster_inner,
    parse_scannable_cluster_inner,
};
use crate::universal_cite::{
    UniversalCiteItem, ZN_CITE_HREF_PREFIX, ZN_CITE_TAG_PREFIX, decode_zn_cite_href,
    encode_zn_cite_href,
};
use crate::{
    CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, CiteSessionKey,
    decode_html_entities,
};

const DOCX_MAIN_XML: &str = "word/document.xml";
const DOCX_FOOTNOTES_XML: &str = "word/footnotes.xml";
const DOCX_ENDNOTES_XML: &str = "word/endnotes.xml";
const ODT_CONTENT_XML: &str = "content.xml";
const ODT_MIMETYPE_ENTRY: &str = "mimetype";
const ZN_BIBLIOGRAPHY_TAG: &str = "zn-bibliography";

// -----------------------------------------------------------------------------
// Public Entrypoints
// -----------------------------------------------------------------------------

/// Preview citations found in a `.docx` archive against `library_items` without modifying bytes.
pub fn preview_docx_bytes(bytes: &[u8], library_items: &[Value]) -> Result<ScanPreviewResult> {
    let (_, clusters, _) = detect_docx(&DocxParts::read(bytes)?);
    Ok(build_preview_from_clusters(
        ScanDocumentKind::Docx,
        &clusters
            .iter()
            .map(|c| (c.line, c.raw_marker.as_str(), c.items.as_slice()))
            .collect::<Vec<_>>(),
        library_items,
    ))
}

/// Surgically scan and format citations in a `.docx` archive, returning the updated `.docx` bytes
/// and scan summary. Only the text parts a citation changed in are written; every other ZIP entry
/// is copied byte-for-byte, and a document with nothing to change is returned as it is.
pub fn scan_docx_bytes(
    bytes: &[u8],
    library_items: &[Value],
    runtime: &CiteRuntime,
    options: &ScanDocumentOptions,
) -> Result<(Vec<u8>, ScanDocumentResult)> {
    let parts = DocxParts::read(bytes)?;
    let (changed, result) = scan_docx_parts(&parts, library_items, runtime, options)?;
    if changed.is_empty() {
        return Ok((bytes.to_vec(), result));
    }
    Ok((rewrite_docx_zip(bytes, &changed)?, result))
}

/// Preview citations found in an `.odt` archive against `library_items` without modifying bytes.
pub fn preview_odt_bytes(bytes: &[u8], library_items: &[Value]) -> Result<ScanPreviewResult> {
    let xml = read_zip_entry_utf8(bytes, ODT_CONTENT_XML)?;
    let (_, clusters, _) = detect_odt(&xml, &OdtStyles::read(&xml))?;
    Ok(build_preview_from_clusters(
        ScanDocumentKind::Odt,
        &clusters
            .iter()
            .map(|c| (c.line, c.raw_marker.as_str(), c.items.as_slice()))
            .collect::<Vec<_>>(),
        library_items,
    ))
}

/// Surgically scan and format citations in an `.odt` archive, returning the updated `.odt` bytes
/// and scan summary. `mimetype` is written first uncompressed per ODF spec, and all other
/// non-`content.xml` entries are copied byte-for-byte.
pub fn scan_odt_bytes(
    bytes: &[u8],
    library_items: &[Value],
    runtime: &CiteRuntime,
    options: &ScanDocumentOptions,
) -> Result<(Vec<u8>, ScanDocumentResult)> {
    let xml = read_zip_entry_utf8(bytes, ODT_CONTENT_XML)?;
    let (new_xml, result) = scan_odt_content_xml(&xml, library_items, runtime, options)?;
    if new_xml == xml {
        return Ok((bytes.to_vec(), result));
    }
    let out_bytes = rewrite_odt_zip(bytes, &new_xml)?;
    Ok((out_bytes, result))
}

// -----------------------------------------------------------------------------
// ZIP Archive Helpers
// -----------------------------------------------------------------------------

fn read_zip_entry_utf8(bytes: &[u8], entry_name: &str) -> Result<String> {
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).context("failed to open document ZIP archive")?;
    let mut file = archive
        .by_name(entry_name)
        .with_context(|| format!("document archive is missing required entry `{entry_name}`"))?;
    let mut content = String::new();
    file.read_to_string(&mut content)
        .with_context(|| format!("failed to read `{entry_name}` as UTF-8"))?;
    Ok(content)
}

/// The parts of a `.docx` that hold citations.
struct DocxParts {
    main: DocxPart,
    footnotes: Option<DocxPart>,
    endnotes: Option<DocxPart>,
}

struct DocxPart {
    name: &'static str,
    xml: String,
    /// Addresses of the part's links by relationship id.
    targets: HashMap<String, String>,
}

impl DocxParts {
    fn read(bytes: &[u8]) -> Result<Self> {
        let notes = |name| {
            let mut archive = ZipArchive::new(Cursor::new(bytes)).ok()?;
            archive.by_name(name).ok()?;
            Some(DocxPart::read(bytes, name))
        };
        Ok(Self {
            main: DocxPart::read(bytes, DOCX_MAIN_XML)?,
            footnotes: notes(DOCX_FOOTNOTES_XML).transpose()?,
            endnotes: notes(DOCX_ENDNOTES_XML).transpose()?,
        })
    }

    fn get(&self, part: DocxPartId) -> Option<&DocxPart> {
        match part {
            None => Some(&self.main),
            Some(NoteKind::Footnote) => self.footnotes.as_ref(),
            Some(NoteKind::Endnote) => self.endnotes.as_ref(),
        }
    }
}

/// A part of a `.docx`: `None` is the main text.
type DocxPartId = Option<NoteKind>;

impl DocxPart {
    fn read(bytes: &[u8], name: &'static str) -> Result<Self> {
        let rels = name.replacen("word/", "word/_rels/", 1) + ".rels";
        Ok(Self {
            name,
            xml: read_zip_entry_utf8(bytes, name)?,
            // a part without links has no relationships part
            targets: read_zip_entry_utf8(bytes, &rels)
                .map(|xml| links::relationship_targets(&xml))
                .unwrap_or_default(),
        })
    }
}

fn rewrite_docx_zip(bytes: &[u8], changed: &[(&'static str, String)]) -> Result<Vec<u8>> {
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).context("failed to open .docx ZIP archive")?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::with_capacity(bytes.len() + 4096)));

    for idx in 0..archive.len() {
        let entry = archive.name_for_index(idx).and_then(Result::ok);
        let new_part = changed
            .iter()
            .find(|(name, _)| entry.as_deref() == Some(*name));
        if let Some((name, xml)) = new_part {
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            writer
                .start_file(*name, opts)
                .with_context(|| format!("failed to start {name} entry"))?;
            writer
                .write_all(xml.as_bytes())
                .with_context(|| format!("failed to write {name}"))?;
        } else {
            let raw = archive
                .by_index_raw(idx)
                .with_context(|| format!("failed to read raw .docx entry #{idx}"))?;
            writer
                .raw_copy_file(raw)
                .with_context(|| format!("failed to raw-copy .docx entry #{idx}"))?;
        }
    }

    let cursor = writer
        .finish()
        .context("failed to finalize .docx ZIP archive")?;
    Ok(cursor.into_inner())
}

fn rewrite_odt_zip(bytes: &[u8], new_content_xml: &str) -> Result<Vec<u8>> {
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).context("failed to open .odt ZIP archive")?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::with_capacity(bytes.len() + 4096)));

    // ODF specification requires `mimetype` to be the first entry, stored uncompressed.
    let mut mimetype_idx: Option<usize> = None;
    for idx in 0..archive.len() {
        if archive.name_for_index(idx).and_then(Result::ok).as_deref() == Some(ODT_MIMETYPE_ENTRY) {
            mimetype_idx = Some(idx);
            break;
        }
    }
    if let Some(m_idx) = mimetype_idx {
        let is_stored = {
            let raw = archive
                .by_index_raw(m_idx)
                .context("failed to inspect .odt mimetype entry")?;
            raw.compression() == CompressionMethod::Stored
        };
        if is_stored {
            let raw = archive
                .by_index_raw(m_idx)
                .context("failed to read raw .odt mimetype entry")?;
            writer
                .raw_copy_file(raw)
                .context("failed to raw-copy .odt mimetype entry")?;
        } else {
            let mut buf = Vec::new();
            {
                let mut f = archive
                    .by_index(m_idx)
                    .context("failed to read .odt mimetype entry")?;
                f.read_to_end(&mut buf)
                    .context("failed to read .odt mimetype bytes")?;
            }
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            writer
                .start_file(ODT_MIMETYPE_ENTRY, opts)
                .context("failed to start .odt mimetype entry")?;
            writer
                .write_all(&buf)
                .context("failed to write .odt mimetype entry")?;
        }
    }

    for idx in 0..archive.len() {
        if Some(idx) == mimetype_idx {
            continue;
        }
        let is_content =
            archive.name_for_index(idx).and_then(Result::ok).as_deref() == Some(ODT_CONTENT_XML);
        if is_content {
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            writer
                .start_file(ODT_CONTENT_XML, opts)
                .context("failed to start content.xml entry")?;
            writer
                .write_all(new_content_xml.as_bytes())
                .context("failed to write content.xml")?;
        } else {
            let raw = archive
                .by_index_raw(idx)
                .with_context(|| format!("failed to read raw .odt entry #{idx}"))?;
            writer
                .raw_copy_file(raw)
                .with_context(|| format!("failed to raw-copy .odt entry #{idx}"))?;
        }
    }

    let cursor = writer
        .finish()
        .context("failed to finalize .odt ZIP archive")?;
    Ok(cursor.into_inner())
}

// -----------------------------------------------------------------------------
// Shared Resolution & Formatting Helpers
// -----------------------------------------------------------------------------

fn encode_zn_cite_tag(items: &[UniversalCiteItem]) -> String {
    let href = encode_zn_cite_href(items);
    href.strip_prefix('#').unwrap_or(&href).to_owned()
}

fn encode_odt_bookmark_name(seq: usize, items: &[UniversalCiteItem]) -> String {
    let href = encode_zn_cite_href(items);
    let payload = href.strip_prefix(ZN_CITE_HREF_PREFIX).unwrap_or(&href);
    format!("{ZN_CITE_TAG_PREFIX}{seq}:{payload}")
}

/// What to look up in the library for a citation link.
fn link_target_items(target: &LinkTarget) -> Vec<ScannedCitationItem> {
    match target {
        LinkTarget::Items(items) => universal_to_scanned_items(items),
        LinkTarget::Cut(address) => vec![ScannedCitationItem {
            // no item has this key, so the citation is reported as not found
            citekey: Some(address.clone()),
            raw_segment: address.clone(),
            ..Default::default()
        }],
    }
}

/// Carries what only a citation link knows into its cluster: the author-only form, and the number
/// of the note it is in when every citation of the document is in a note of one kind.
fn apply_link_details<'a>(
    clusters: &mut [CiteCluster],
    link_of: impl Fn(usize) -> Option<(&'a LinkTarget, Option<(NoteKind, u32)>)>,
) {
    let notes: Vec<_> = (0..clusters.len())
        .map(|idx| link_of(idx).and_then(|(_, note)| note))
        .collect();
    let kind = notes.first().copied().flatten().map(|(kind, _)| kind);
    let all_in_notes = kind.is_some() && notes.iter().all(|n| n.map(|(k, _)| k) == kind);
    for (idx, cluster) in clusters.iter_mut().enumerate() {
        if let Some((LinkTarget::Items(items), _)) = link_of(idx) {
            for (cluster_item, item) in cluster.items.iter_mut().zip(items) {
                cluster_item.author_only = item.author_only;
            }
        }
        if all_in_notes {
            cluster.note_index = notes[idx].map(|(_, number)| number);
        }
    }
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

fn build_preview_from_clusters(
    kind: ScanDocumentKind,
    clusters: &[(usize, &str, &[ScannedCitationItem])],
    library_items: &[Value],
) -> ScanPreviewResult {
    let index = LibraryIndex::build(library_items);
    let mut matched_clusters = 0usize;
    let mut partial_clusters = 0usize;
    let mut unmatched_markers = Vec::new();
    let mut preview = Vec::with_capacity(clusters.len());

    for &(line, raw_marker, items) in clusters {
        let mut matched_keys = Vec::new();
        let mut matched_titles = Vec::new();
        let mut unmatched_queries = Vec::new();

        for item in items {
            match index.resolve(item) {
                Ok(found) => {
                    matched_keys.push(found.item_key.clone());
                    matched_titles.push(if found.title.is_empty() {
                        found.item_key.clone()
                    } else {
                        found.title.clone()
                    });
                }
                Err(query) => {
                    unmatched_queries.push(query.clone());
                    unmatched_markers.push(UnmatchedMarker {
                        line,
                        raw_marker: raw_marker.to_owned(),
                        query,
                    });
                }
            }
        }

        if !items.is_empty() && unmatched_queries.is_empty() {
            matched_clusters += 1;
        } else if !matched_keys.is_empty() {
            partial_clusters += 1;
        }
        preview.push(ScanPreviewRow {
            line,
            raw_marker: raw_marker.to_owned(),
            matched_keys,
            matched_titles,
            unmatched_queries,
        });
    }

    ScanPreviewResult {
        kind,
        total_clusters: clusters.len(),
        matched_clusters,
        partial_clusters,
        unmatched_markers,
        preview,
    }
}

struct ResolvedDocPlan {
    cite_clusters: Vec<CiteCluster>,
    cluster_to_idx: Vec<usize>,
    cluster_universal_items: Vec<Vec<UniversalCiteItem>>,
    referenced_values: Vec<Value>,
    partial_clusters: usize,
    unmatched_markers: Vec<UnmatchedMarker>,
    preview: Vec<ScanPreviewRow>,
}

fn resolve_detected_clusters(
    clusters: &[(usize, &str, &[ScannedCitationItem])],
    library_items: &[Value],
) -> ResolvedDocPlan {
    let index = LibraryIndex::build(library_items);
    let mut cite_clusters: Vec<CiteCluster> = Vec::new();
    let mut cluster_to_idx: Vec<usize> = Vec::new();
    let mut cluster_universal_items: Vec<Vec<UniversalCiteItem>> = Vec::new();
    let mut referenced_keys: HashSet<String> = HashSet::new();
    let mut referenced_values: Vec<Value> = Vec::new();
    let mut partial_clusters = 0usize;
    let mut unmatched_markers = Vec::new();
    let mut preview = Vec::with_capacity(clusters.len());

    for (idx, &(line, raw_marker, items)) in clusters.iter().enumerate() {
        let mut matched_keys = Vec::new();
        let mut matched_titles = Vec::new();
        let mut unmatched_queries = Vec::new();
        let mut csl_items = Vec::new();
        let mut universal_items = Vec::new();
        let mut resolved_values: HashMap<String, Value> = HashMap::new();

        for item in items {
            match index.resolve(item) {
                Ok(found) => {
                    matched_keys.push(found.item_key.clone());
                    matched_titles.push(if found.title.is_empty() {
                        found.item_key.clone()
                    } else {
                        found.title.clone()
                    });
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
                }
                Err(query) => {
                    unmatched_queries.push(query.clone());
                    unmatched_markers.push(UnmatchedMarker {
                        line,
                        raw_marker: raw_marker.to_owned(),
                        query,
                    });
                }
            }
        }

        if !csl_items.is_empty() && unmatched_queries.is_empty() {
            for csl_item in &csl_items {
                if referenced_keys.insert(csl_item.id.clone())
                    && let Some(val) = resolved_values.remove(&csl_item.id)
                {
                    referenced_values.push(val);
                }
            }
            cite_clusters.push(CiteCluster {
                id: format!("ooxml-{}", cite_clusters.len() + 1),
                items: csl_items,
                note_index: None,
                unsorted: false,
            });
            cluster_to_idx.push(idx);
            cluster_universal_items.push(universal_items);
        } else if !matched_keys.is_empty() {
            partial_clusters += 1;
        }

        preview.push(ScanPreviewRow {
            line,
            raw_marker: raw_marker.to_owned(),
            matched_keys,
            matched_titles,
            unmatched_queries,
        });
    }

    ResolvedDocPlan {
        cite_clusters,
        cluster_to_idx,
        cluster_universal_items,
        referenced_values,
        partial_clusters,
        unmatched_markers,
        preview,
    }
}

fn format_resolved_doc_plan(
    mut plan: ResolvedDocPlan,
    runtime: &CiteRuntime,
    options: &ScanDocumentOptions,
    session_doc_id: &str,
) -> Result<(ResolvedDocPlan, Vec<String>, Vec<String>)> {
    if plan.cite_clusters.is_empty() {
        return Ok((plan, Vec::new(), Vec::new()));
    }

    let is_note_style = runtime
        .style_summary(&options.style_id, options.locale.as_deref())
        .map(|s| s.class == "note")
        .unwrap_or(false);
    for (idx, cluster) in plan.cite_clusters.iter_mut().enumerate() {
        cluster.note_index =
            is_note_style.then(|| cluster.note_index.unwrap_or((idx + 1) as u32));
    }

    let session_key = CiteSessionKey::new(
        session_doc_id,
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

// -----------------------------------------------------------------------------
// Inline Marker Scanner (Plain Logical Text Inside Paragraph Runs)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct LogicalMarkerMatch {
    start: usize,
    end: usize,
    raw_marker: String,
    items: Vec<ScannedCitationItem>,
}

fn scan_inline_markers_logical(text: &str) -> Vec<LogicalMarkerMatch> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] == b'[' {
            if let Some(close_rel) = find_logical_closing_delim(&text[i + 1..], b'[', b']') {
                let close = i + 1 + close_rel;
                let followed_by_paren = close + 1 < len && bytes[close + 1] == b'(';
                if !followed_by_paren {
                    let inner = &text[i + 1..close];
                    if let Some(items) = parse_pandoc_cluster_inner(inner) {
                        out.push(LogicalMarkerMatch {
                            start: i,
                            end: close + 1,
                            raw_marker: text[i..=close].to_owned(),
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
            if let Some(close_rel) = find_logical_closing_delim(&text[i + 1..], b'{', b'}') {
                let close = i + 1 + close_rel;
                let inner = &text[i + 1..close];
                if let Some(items) = parse_scannable_cluster_inner(inner) {
                    out.push(LogicalMarkerMatch {
                        start: i,
                        end: close + 1,
                        raw_marker: text[i..=close].to_owned(),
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

    out
}

fn find_logical_closing_delim(slice: &str, open: u8, close: u8) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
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
// UTF-8-Safe Surgical XML Primitives
// -----------------------------------------------------------------------------

fn line_number_at(xml: &str, byte_offset: usize) -> usize {
    xml[..byte_offset.min(xml.len())]
        .bytes()
        .filter(|&b| b == b'\n')
        .count()
        + 1
}

fn escape_xml_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_xml_attr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn skip_xml_special(xml: &str, start: usize) -> Option<usize> {
    let slice = &xml[start..];
    if slice.starts_with("<!--") {
        let end_rel = slice[4..].find("-->")?;
        return Some(start + 4 + end_rel + 3);
    }
    if slice.starts_with("<![CDATA[") {
        let end_rel = slice[9..].find("]]>")?;
        return Some(start + 9 + end_rel + 3);
    }
    if slice.starts_with("<?") {
        let end_rel = slice[2..].find("?>")?;
        return Some(start + 2 + end_rel + 2);
    }
    if slice.starts_with("<!") {
        let gt = find_xml_tag_end(xml, start)?;
        return Some(gt + 1);
    }
    None
}

fn find_xml_tag_end(xml: &str, open_lt: usize) -> Option<usize> {
    let bytes = xml.as_bytes();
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

#[derive(Debug, Clone, Copy)]
struct XmlTagInfo<'a> {
    start: usize,
    end: usize,
    name: &'a str,
    is_close: bool,
    is_self_closing: bool,
}

fn parse_xml_tag_at(xml: &str, open_lt: usize) -> Option<XmlTagInfo<'_>> {
    let gt = find_xml_tag_end(xml, open_lt)?;
    let inner = xml[open_lt + 1..gt].trim();
    if inner.is_empty() || inner.starts_with('!') || inner.starts_with('?') {
        return None;
    }
    let is_close = inner.starts_with('/');
    let is_self_closing = !is_close && inner.ends_with('/');
    let name_src = inner.trim_start_matches('/').trim_start();
    let name = name_src
        .split(|c: char| c.is_whitespace() || c == '/')
        .next()
        .unwrap_or("");
    if name.is_empty() {
        return None;
    }
    Some(XmlTagInfo {
        start: open_lt,
        end: gt + 1,
        name,
        is_close,
        is_self_closing,
    })
}

fn find_matching_xml_element_end(xml: &str, elem_start: usize, target_name: &str) -> Option<usize> {
    let first = parse_xml_tag_at(xml, elem_start)?;
    if first.name != target_name || first.is_close {
        return None;
    }
    if first.is_self_closing {
        return Some(first.end);
    }

    let bytes = xml.as_bytes();
    let mut i = first.end;
    let mut depth = 1usize;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after_special) = skip_xml_special(xml, i) {
            i = after_special;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if tag.name == target_name {
            if tag.is_close {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(tag.end);
                }
            } else if !tag.is_self_closing {
                depth += 1;
            }
        }
        i = tag.end;
    }
    None
}

fn extract_xml_attr(tag_slice: &str, attr_name: &str) -> Option<String> {
    let inner = tag_slice
        .strip_prefix('<')?
        .strip_suffix('>')?
        .trim_end_matches('/')
        .trim();
    let after_name = inner
        .find(|c: char| c.is_whitespace())
        .unwrap_or(inner.len());
    let attrs = &inner[after_name..];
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
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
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
                if name == attr_name {
                    return Some(decode_html_entities(val));
                }
            }
        }
    }
    None
}

fn find_direct_child_element(
    xml: &str,
    parent_inner_start: usize,
    parent_inner_end: usize,
    child_name: &str,
) -> Option<(usize, usize)> {
    let bytes = xml.as_bytes();
    let mut i = parent_inner_start;
    while i < parent_inner_end {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if tag.is_close {
            return None;
        }
        let elem_end = find_matching_xml_element_end(xml, i, tag.name).unwrap_or(tag.end);
        if tag.name == child_name {
            return Some((i, elem_end));
        }
        i = elem_end;
    }
    None
}

// -----------------------------------------------------------------------------
// Surgical OOXML (.docx) Engine
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct DocxRunPiece {
    run_start: usize,
    run_end: usize,
    rpr_xml: Option<String>,
    text: String,
    logical_start: usize,
    logical_end: usize,
}

#[derive(Debug, Clone)]
struct DocxRunGroup {
    pieces: Vec<DocxRunPiece>,
}

#[derive(Debug, Clone)]
enum DocxSpanSource {
    ExistingSdt {
        sdt_start: usize,
        sdt_end: usize,
        base_rpr: Option<String>,
    },
    RunGroupMarker {
        group_idx: usize,
        logical_start: usize,
        logical_end: usize,
    },
    Link {
        link: DocxLink,
        part: DocxPartId,
        note: Option<(NoteKind, u32)>,
    },
}

#[derive(Debug, Clone)]
struct DocxDetectedCluster {
    line: usize,
    raw_marker: String,
    items: Vec<ScannedCitationItem>,
    source: DocxSpanSource,
}

fn sdt_tag_value(xml: &str, sdt_start: usize, sdt_end: usize) -> Option<String> {
    let open = parse_xml_tag_at(xml, sdt_start)?;
    let close_start = xml[sdt_start..sdt_end]
        .rfind("</w:sdt>")
        .map(|rel| sdt_start + rel)
        .unwrap_or(sdt_end);
    let (pr_start, pr_end) = find_direct_child_element(xml, open.end, close_start, "w:sdtPr")?;
    let pr_open = parse_xml_tag_at(xml, pr_start)?;
    let pr_close = xml[pr_start..pr_end]
        .rfind("</w:sdtPr>")
        .map(|rel| pr_start + rel)
        .unwrap_or(pr_end);
    let (tag_start, _tag_end) = find_direct_child_element(xml, pr_open.end, pr_close, "w:tag")?;
    let tag_info = parse_xml_tag_at(xml, tag_start)?;
    extract_xml_attr(&xml[tag_info.start..tag_info.end], "w:val")
}

fn find_docx_bibliography_sdt(xml: &str) -> Option<(usize, usize)> {
    let bytes = xml.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if !tag.is_close
            && !tag.is_self_closing
            && tag.name == "w:sdt"
            && let Some(sdt_end) = find_matching_xml_element_end(xml, i, "w:sdt")
        {
            if sdt_tag_value(xml, i, sdt_end).as_deref() == Some(ZN_BIBLIOGRAPHY_TAG) {
                return Some((i, sdt_end));
            }
        }
        i = tag.end;
    }
    None
}

fn find_docx_body_range(xml: &str) -> Option<(usize, usize)> {
    let bytes = xml.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if !tag.is_close
            && !tag.is_self_closing
            && tag.name == "w:body"
            && let Some(body_end) = find_matching_xml_element_end(xml, i, "w:body")
        {
            let close_start = xml[i..body_end]
                .rfind("</w:body>")
                .map(|rel| i + rel)
                .unwrap_or(body_end);
            return Some((tag.end, close_start));
        }
        i = tag.end;
    }
    None
}

fn find_docx_body_bib_insert_pos(xml: &str) -> Option<usize> {
    let (body_inner_start, body_close_start) = find_docx_body_range(xml)?;
    let bytes = xml.as_bytes();
    let mut i = body_inner_start;
    let mut last_sect_pr: Option<usize> = None;

    while i < body_close_start {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if tag.is_close {
            break;
        }
        let elem_end = find_matching_xml_element_end(xml, i, tag.name).unwrap_or(tag.end);
        if tag.name == "w:sectPr" {
            last_sect_pr = Some(i);
        }
        i = elem_end;
    }

    Some(last_sect_pr.unwrap_or(body_close_start))
}

/// Every citation of a `.docx` in reading order: a note's citations come where the note is
/// referred to.
fn detect_docx(
    parts: &DocxParts,
) -> (
    Vec<DocxRunGroup>,
    Vec<DocxDetectedCluster>,
    Option<(usize, usize)>,
) {
    let xml = parts.main.xml.as_str();
    let (groups, clusters, bib_sdt) = parse_docx_clusters(xml);
    let body = find_docx_body_range(xml).unwrap_or((0, xml.len()));
    let (body_links, references) = links::docx_links(xml, body, &parts.main.targets);

    let mut found: Vec<((usize, usize), DocxDetectedCluster)> = clusters
        .into_iter()
        .map(|cluster| {
            let pos = match &cluster.source {
                DocxSpanSource::ExistingSdt { sdt_start, .. } => *sdt_start,
                DocxSpanSource::RunGroupMarker {
                    group_idx,
                    logical_start,
                    ..
                } => groups[*group_idx]
                    .pieces
                    .iter()
                    .find(|p| p.logical_end > *logical_start)
                    .map_or(0, |p| p.run_start),
                DocxSpanSource::Link { link, .. } => link.pos,
            };
            ((pos, 0), cluster)
        })
        // the text of a citation link is not a marker, whatever it looks like
        .filter(|((pos, _), _)| !body_links.iter().any(|link| link.covers(*pos)))
        .collect();

    let mut add = |link: DocxLink, key, part: DocxPartId, note| {
        let part_xml = parts.get(part).map_or(xml, |p| p.xml.as_str());
        let cluster = DocxDetectedCluster {
            line: line_number_at(part_xml, link.pos),
            raw_marker: link.text(),
            items: link_target_items(&link.target),
            source: DocxSpanSource::Link { link, part, note },
        };
        found.push((key, cluster));
    };
    for link in body_links {
        add(link.clone(), (link.pos, 0), None, None);
    }
    for (kind, element) in [
        (NoteKind::Footnote, "w:footnote"),
        (NoteKind::Endnote, "w:endnote"),
    ] {
        let Some(part) = parts.get(Some(kind)) else {
            continue;
        };
        let notes = docx_note_ranges(&part.xml, element);
        for (number, reference) in references.iter().filter(|r| r.kind == kind).enumerate() {
            let Some(&range) = notes.get(&reference.id) else {
                continue;
            };
            for link in links::docx_links(&part.xml, range, &part.targets).0 {
                let key = (reference.pos, link.pos);
                add(link, key, Some(kind), Some((kind, number as u32 + 1)));
            }
        }
    }
    found.sort_by_key(|(key, _)| *key);
    let clusters = found.into_iter().map(|(_, cluster)| cluster).collect();
    (groups, clusters, bib_sdt)
}

/// Where each note is in `word/footnotes.xml` or `word/endnotes.xml`, by id.
fn docx_note_ranges(xml: &str, element: &str) -> HashMap<String, (usize, usize)> {
    let open = format!("<{element} ");
    let mut notes = HashMap::new();
    let mut from = 0;
    while let Some(start) = xml[from..].find(&open).map(|rel| from + rel) {
        let Some(tag) = parse_xml_tag_at(xml, start) else {
            break;
        };
        let end = find_matching_xml_element_end(xml, start, element).unwrap_or(tag.end);
        if let Some(id) = extract_xml_attr(&xml[tag.start..tag.end], "w:id") {
            notes.insert(id, (tag.end, end));
        }
        from = end;
    }
    notes
}

fn parse_docx_clusters(
    xml: &str,
) -> (
    Vec<DocxRunGroup>,
    Vec<DocxDetectedCluster>,
    Option<(usize, usize)>,
) {
    let bib_sdt = find_docx_bibliography_sdt(xml);
    let (scan_start, scan_end) = find_docx_body_range(xml).unwrap_or((0, xml.len()));

    let mut groups: Vec<DocxRunGroup> = Vec::new();
    let mut clusters: Vec<DocxDetectedCluster> = Vec::new();

    let bytes = xml.as_bytes();
    let mut i = scan_start;
    while i < scan_end {
        if let Some((bib_s, bib_e)) = bib_sdt
            && i >= bib_s
            && i < bib_e
        {
            i = bib_e;
            continue;
        }
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if !tag.is_close && !tag.is_self_closing {
            match tag.name {
                // Skip Track Changes deletions and non-prose figure/fallback containers.
                "w:del" | "w:drawing" | "mc:Fallback" => {
                    i = find_matching_xml_element_end(xml, i, tag.name).unwrap_or(tag.end);
                    continue;
                }
                "w:p" => {
                    let p_end = find_matching_xml_element_end(xml, i, "w:p").unwrap_or(tag.end);
                    let p_close = xml[i..p_end]
                        .rfind("</w:p>")
                        .map(|rel| i + rel)
                        .unwrap_or(p_end);
                    scan_docx_paragraph_children(xml, tag.end, p_close, &mut groups, &mut clusters);
                    i = p_end;
                    continue;
                }
                _ => {}
            }
        }
        i = tag.end;
    }

    (groups, clusters, bib_sdt)
}

fn flush_docx_run_group(
    xml: &str,
    pending_pieces: &mut Vec<DocxRunPiece>,
    pending_logical: &mut String,
    groups: &mut Vec<DocxRunGroup>,
    clusters: &mut Vec<DocxDetectedCluster>,
) {
    if pending_pieces.is_empty() {
        pending_logical.clear();
        return;
    }
    let matches = scan_inline_markers_logical(pending_logical);
    if !matches.is_empty() {
        let group_idx = groups.len();
        let line_offset = pending_pieces.first().map_or(0, |p| p.run_start);
        let line = line_number_at(xml, line_offset);
        for m in matches {
            clusters.push(DocxDetectedCluster {
                line,
                raw_marker: m.raw_marker,
                items: m.items,
                source: DocxSpanSource::RunGroupMarker {
                    group_idx,
                    logical_start: m.start,
                    logical_end: m.end,
                },
            });
        }
        groups.push(DocxRunGroup {
            pieces: std::mem::take(pending_pieces),
        });
        pending_logical.clear();
    } else {
        pending_pieces.clear();
        pending_logical.clear();
    }
}

fn scan_docx_paragraph_children(
    xml: &str,
    inner_start: usize,
    inner_end: usize,
    groups: &mut Vec<DocxRunGroup>,
    clusters: &mut Vec<DocxDetectedCluster>,
) {
    let bytes = xml.as_bytes();
    let mut i = inner_start;
    let mut pending_pieces: Vec<DocxRunPiece> = Vec::new();
    let mut pending_logical = String::new();

    while i < inner_end {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if tag.is_close {
            break;
        }
        let elem_end = find_matching_xml_element_end(xml, i, tag.name).unwrap_or(tag.end);

        match tag.name {
            // Word spellcheck squiggles split typed citekeys across runs; ignore without breaking coalescing.
            "w:proofErr" => {
                i = elem_end;
            }
            // Paragraph properties: preserve untouched.
            "w:pPr" => {
                i = elem_end;
            }
            // Track Changes deletion: NEVER count, number, or mutate!
            "w:del" => {
                flush_docx_run_group(
                    xml,
                    &mut pending_pieces,
                    &mut pending_logical,
                    groups,
                    clusters,
                );
                i = elem_end;
            }
            // Track Changes insertion: descend while preserving `<w:ins ...>` wrapper.
            "w:ins" if !tag.is_self_closing => {
                flush_docx_run_group(
                    xml,
                    &mut pending_pieces,
                    &mut pending_logical,
                    groups,
                    clusters,
                );
                let close_start = xml[i..elem_end]
                    .rfind("</w:ins>")
                    .map(|rel| i + rel)
                    .unwrap_or(elem_end);
                scan_docx_paragraph_children(xml, tag.end, close_start, groups, clusters);
                i = elem_end;
            }
            // Inline Structured Document Tag: detect previously formatted `zn-cite:...` controls.
            "w:sdt" if !tag.is_self_closing => {
                flush_docx_run_group(
                    xml,
                    &mut pending_pieces,
                    &mut pending_logical,
                    groups,
                    clusters,
                );
                if let Some(tag_val) = sdt_tag_value(xml, i, elem_end)
                    && let Some(u_items) = decode_zn_cite_href(&tag_val)
                {
                    let base_rpr = extract_first_rpr_in_slice(&xml[i..elem_end])
                        .and_then(|r| strip_emphasis_from_rpr(&r));
                    clusters.push(DocxDetectedCluster {
                        line: line_number_at(xml, i),
                        raw_marker: tag_val,
                        items: universal_to_scanned_items(&u_items),
                        source: DocxSpanSource::ExistingSdt {
                            sdt_start: i,
                            sdt_end: elem_end,
                            base_rpr,
                        },
                    });
                } else {
                    // Non-Zinc content control: descend into `<w:sdtContent>` if present.
                    let close_start = xml[i..elem_end]
                        .rfind("</w:sdt>")
                        .map(|rel| i + rel)
                        .unwrap_or(elem_end);
                    if let Some((c_start, c_end)) =
                        find_direct_child_element(xml, tag.end, close_start, "w:sdtContent")
                        && let Some(c_open) = parse_xml_tag_at(xml, c_start)
                    {
                        let c_close = xml[c_start..c_end]
                            .rfind("</w:sdtContent>")
                            .map(|rel| c_start + rel)
                            .unwrap_or(c_end);
                        scan_docx_paragraph_children(xml, c_open.end, c_close, groups, clusters);
                    }
                }
                i = elem_end;
            }
            // Word run `<w:r>`: coalesce simple text runs.
            "w:r" if !tag.is_self_closing => {
                if let Some((rpr_xml, text)) = extract_simple_docx_run(xml, i, elem_end) {
                    let logical_start = pending_logical.len();
                    pending_logical.push_str(&text);
                    let logical_end = pending_logical.len();
                    pending_pieces.push(DocxRunPiece {
                        run_start: i,
                        run_end: elem_end,
                        rpr_xml,
                        text,
                        logical_start,
                        logical_end,
                    });
                } else {
                    flush_docx_run_group(
                        xml,
                        &mut pending_pieces,
                        &mut pending_logical,
                        groups,
                        clusters,
                    );
                }
                i = elem_end;
            }
            // Figures, equations, hyperlinks, comment anchors, fields, etc.: flush & preserve untouched.
            _ => {
                flush_docx_run_group(
                    xml,
                    &mut pending_pieces,
                    &mut pending_logical,
                    groups,
                    clusters,
                );
                i = elem_end;
            }
        }
    }

    flush_docx_run_group(
        xml,
        &mut pending_pieces,
        &mut pending_logical,
        groups,
        clusters,
    );
}

fn extract_simple_docx_run(
    xml: &str,
    run_start: usize,
    run_end: usize,
) -> Option<(Option<String>, String)> {
    let open = parse_xml_tag_at(xml, run_start)?;
    let close_start = xml[run_start..run_end]
        .rfind("</w:r>")
        .map(|rel| run_start + rel)
        .unwrap_or(run_end);

    let mut rpr_xml: Option<String> = None;
    let mut text = String::new();
    let mut saw_t = false;

    let bytes = xml.as_bytes();
    let mut i = open.end;
    while i < close_start {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if tag.is_close {
            break;
        }
        let elem_end = find_matching_xml_element_end(xml, i, tag.name).unwrap_or(tag.end);
        match tag.name {
            "w:rPr" => {
                rpr_xml = Some(xml[i..elem_end].to_owned());
            }
            "w:t" => {
                saw_t = true;
                if !tag.is_self_closing {
                    let t_close = xml[i..elem_end]
                        .rfind("</w:t>")
                        .map(|rel| i + rel)
                        .unwrap_or(elem_end);
                    text.push_str(&decode_html_entities(&xml[tag.end..t_close]));
                }
            }
            // Any non-text content (`<w:drawing>`, `<w:fldChar>`, `<w:br>`, `<w:tab>`, `<w:delText>`, etc.)
            // disqualifies this run from coalescing so we never corrupt it.
            _ => return None,
        }
        i = elem_end;
    }

    if saw_t { Some((rpr_xml, text)) } else { None }
}

fn extract_first_rpr_in_slice(slice: &str) -> Option<String> {
    let bytes = slice.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(slice, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(slice, i) else {
            i += 1;
            continue;
        };
        if !tag.is_close && tag.name == "w:rPr" {
            let end = find_matching_xml_element_end(slice, i, "w:rPr").unwrap_or(tag.end);
            return Some(slice[i..end].to_owned());
        }
        i = tag.end;
    }
    None
}

fn strip_emphasis_from_rpr(rpr_xml: &str) -> Option<String> {
    let open = parse_xml_tag_at(rpr_xml, 0)?;
    if open.is_self_closing {
        return None;
    }
    let close_start = rpr_xml.rfind("</w:rPr>")?;
    let mut kept = String::new();
    let bytes = rpr_xml.as_bytes();
    let mut i = open.end;
    while i < close_start {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(rpr_xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(rpr_xml, i) else {
            i += 1;
            continue;
        };
        if tag.is_close {
            break;
        }
        let elem_end = find_matching_xml_element_end(rpr_xml, i, tag.name).unwrap_or(tag.end);
        let is_emphasis = matches!(
            tag.name,
            "w:i" | "w:iCs" | "w:b" | "w:bCs" | "w:u" | "w:smallCaps" | "w:vertAlign"
        );
        if !is_emphasis {
            kept.push_str(&rpr_xml[i..elem_end]);
        }
        i = elem_end;
    }
    if kept.trim().is_empty() {
        None
    } else {
        Some(format!("<w:rPr>{kept}</w:rPr>"))
    }
}

fn rpr_inner_xml(rpr_xml: Option<&str>) -> &str {
    let Some(rpr) = rpr_xml else {
        return "";
    };
    let Some(open) = parse_xml_tag_at(rpr, 0) else {
        return "";
    };
    if open.is_self_closing {
        return "";
    }
    let Some(close_start) = rpr.rfind("</w:rPr>") else {
        return "";
    };
    &rpr[open.end..close_start]
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct InlineRunStyle {
    italic: bool,
    bold: bool,
    underline: bool,
    small_caps: bool,
    superscript: bool,
    subscript: bool,
}

#[derive(Debug, Clone)]
struct StyledTextSegment {
    text: String,
    style: InlineRunStyle,
    line_break: bool,
}

fn parse_citeproc_html_segments(html: &str) -> Vec<StyledTextSegment> {
    let mut segments: Vec<StyledTextSegment> = Vec::new();
    let mut italic_depth = 0usize;
    let mut bold_depth = 0usize;
    let mut underline_depth = 0usize;
    let mut super_depth = 0usize;
    let mut sub_depth = 0usize;
    let mut scaps_depth = 0usize;
    let mut span_stack: Vec<u8> = Vec::new(); // bitmask: 1=italic, 2=bold, 4=scaps
    let mut pending_div_space = false;

    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] == b'<'
            && let Some(gt) = find_xml_tag_end(html, i)
        {
            let tag_raw = html[i + 1..gt].trim();
            let lower = tag_raw.to_ascii_lowercase();
            let is_close = lower.starts_with('/');
            let name = lower
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("");

            match (name, is_close) {
                ("i" | "em", false) => italic_depth += 1,
                ("i" | "em", true) => italic_depth = italic_depth.saturating_sub(1),
                ("b" | "strong", false) => bold_depth += 1,
                ("b" | "strong", true) => bold_depth = bold_depth.saturating_sub(1),
                ("u", false) => underline_depth += 1,
                ("u", true) => underline_depth = underline_depth.saturating_sub(1),
                ("sup", false) => super_depth += 1,
                ("sup", true) => super_depth = super_depth.saturating_sub(1),
                ("sub", false) => sub_depth += 1,
                ("sub", true) => sub_depth = sub_depth.saturating_sub(1),
                ("br", false) => {
                    segments.push(StyledTextSegment {
                        text: String::new(),
                        style: InlineRunStyle::default(),
                        line_break: true,
                    });
                }
                ("div", true) => {
                    if let Some(last) = segments.last()
                        && !last.line_break
                        && !last.text.is_empty()
                        && !last.text.ends_with(char::is_whitespace)
                    {
                        pending_div_space = true;
                    }
                }
                ("span", false) => {
                    let mut flags = 0u8;
                    if lower.contains("small-caps") {
                        scaps_depth += 1;
                        flags |= 4;
                    }
                    if lower.contains("font-style:italic") || lower.contains("font-style: italic") {
                        italic_depth += 1;
                        flags |= 1;
                    }
                    if lower.contains("font-weight:bold") || lower.contains("font-weight: bold") {
                        bold_depth += 1;
                        flags |= 2;
                    }
                    span_stack.push(flags);
                }
                ("span", true) => {
                    if let Some(flags) = span_stack.pop() {
                        if flags & 1 != 0 {
                            italic_depth = italic_depth.saturating_sub(1);
                        }
                        if flags & 2 != 0 {
                            bold_depth = bold_depth.saturating_sub(1);
                        }
                        if flags & 4 != 0 {
                            scaps_depth = scaps_depth.saturating_sub(1);
                        }
                    }
                }
                _ => {}
            }
            i = gt + 1;
            continue;
        }

        let next_lt = html[i..].find('<').map_or(len, |rel| i + rel);
        let decoded = decode_html_entities(&html[i..next_lt]);
        if !decoded.is_empty() {
            let mut text = String::new();
            if pending_div_space {
                if !decoded.starts_with(char::is_whitespace) {
                    text.push(' ');
                }
                pending_div_space = false;
            }
            text.push_str(&decoded);
            segments.push(StyledTextSegment {
                text,
                style: InlineRunStyle {
                    italic: italic_depth > 0,
                    bold: bold_depth > 0,
                    underline: underline_depth > 0,
                    small_caps: scaps_depth > 0,
                    superscript: super_depth > 0,
                    subscript: sub_depth > 0,
                },
                line_break: false,
            });
        }
        i = next_lt;
    }

    segments
}

/// Order of the elements in `<w:rPr>` (the schema's `CT_RPr` sequence).
const RPR_ORDER: &[&str] = &[
    "w:rStyle", "w:rFonts", "w:b", "w:bCs", "w:i", "w:iCs", "w:caps", "w:smallCaps", "w:strike",
    "w:dstrike", "w:outline", "w:shadow", "w:emboss", "w:imprint", "w:noProof", "w:snapToGrid",
    "w:vanish", "w:webHidden", "w:color", "w:spacing", "w:w", "w:kern", "w:position", "w:sz",
    "w:szCs", "w:highlight", "w:u", "w:effect", "w:bdr", "w:shd", "w:fitText", "w:vertAlign",
    "w:rtl", "w:cs", "w:em", "w:lang", "w:eastAsianLayout", "w:specVanish", "w:oMath",
];

/// Put `element` (named `name`) into the content of a `<w:rPr>`, in place of one with that name.
fn set_run_property(inner: &mut String, name: &str, element: &str) {
    let rank = |n: &str| RPR_ORDER.iter().position(|o| *o == n).unwrap_or(usize::MAX);
    let mut i = 0;
    while let Some(at) = inner[i..].find('<').map(|rel| i + rel) {
        let Some(tag) = parse_xml_tag_at(inner, at) else {
            break;
        };
        let end = find_matching_xml_element_end(inner, at, tag.name).unwrap_or(tag.end);
        if tag.name == name {
            inner.replace_range(at..end, element);
            return;
        }
        if rank(tag.name) > rank(name) {
            inner.insert_str(at, element);
            return;
        }
        i = end;
    }
    inner.push_str(element);
}

/// Convert `citeproc-rs` HTML into valid OOXML `<w:r>` runs with `<w:i/>`, `<w:b/>`,
/// `<w:u w:val="single"/>`, `<w:smallCaps/>`, and `<w:vertAlign w:val="superscript|subscript"/>`.
pub fn html_to_ooxml_runs(html: &str, base_rpr: Option<&str>) -> String {
    let base_inner = rpr_inner_xml(base_rpr);
    let segments = parse_citeproc_html_segments(html.trim());
    let mut out = String::with_capacity(html.len() + 64);

    for seg in segments {
        if seg.line_break {
            out.push_str("<w:r><w:br/></w:r>");
            continue;
        }
        if seg.text.is_empty() {
            continue;
        }
        let mut rpr_parts = String::from(base_inner);
        let mut set = |name, element| set_run_property(&mut rpr_parts, name, element);
        if seg.style.bold {
            set("w:b", "<w:b/>");
        }
        if seg.style.italic {
            set("w:i", "<w:i/>");
        }
        if seg.style.underline {
            set("w:u", r#"<w:u w:val="single"/>"#);
        }
        if seg.style.small_caps {
            set("w:smallCaps", "<w:smallCaps/>");
        }
        if seg.style.superscript {
            set("w:vertAlign", r#"<w:vertAlign w:val="superscript"/>"#);
        } else if seg.style.subscript {
            set("w:vertAlign", r#"<w:vertAlign w:val="subscript"/>"#);
        }

        out.push_str("<w:r>");
        if !rpr_parts.is_empty() {
            out.push_str("<w:rPr>");
            out.push_str(&rpr_parts);
            out.push_str("</w:rPr>");
        }
        out.push_str(r#"<w:t xml:space="preserve">"#);
        out.push_str(&escape_xml_text(&seg.text));
        out.push_str("</w:t></w:r>");
    }

    out
}

fn build_docx_citation_sdt(
    universal_items: &[UniversalCiteItem],
    formatted_html: &str,
    base_rpr: Option<&str>,
) -> String {
    let tag_val = encode_zn_cite_tag(universal_items);
    let runs = html_to_ooxml_runs(formatted_html, base_rpr);
    format!(
        r#"<w:sdt><w:sdtPr><w:tag w:val="{}"/></w:sdtPr><w:sdtContent>{runs}</w:sdtContent></w:sdt>"#,
        escape_xml_attr(&tag_val)
    )
}

fn build_docx_bibliography_sdt(entries_html: &[String]) -> String {
    let mut content =
        String::from(r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>References</w:t></w:r></w:p>"#);
    for entry in entries_html {
        let runs = html_to_ooxml_runs(entry, None);
        if !runs.is_empty() {
            content.push_str("<w:p>");
            content.push_str(&runs);
            content.push_str("</w:p>");
        }
    }
    format!(
        r#"<w:sdt><w:sdtPr><w:tag w:val="{ZN_BIBLIOGRAPHY_TAG}"/></w:sdtPr><w:sdtContent>{content}</w:sdtContent></w:sdt>"#
    )
}

fn emit_docx_gap_runs(group: &DocxRunGroup, gap_start: usize, gap_end: usize, out: &mut String) {
    if gap_start >= gap_end {
        return;
    }
    for piece in &group.pieces {
        let seg_start = gap_start.max(piece.logical_start);
        let seg_end = gap_end.min(piece.logical_end);
        if seg_start < seg_end {
            let local_start = seg_start - piece.logical_start;
            let local_end = seg_end - piece.logical_start;
            if let Some(slice) = piece.text.get(local_start..local_end) {
                out.push_str("<w:r>");
                if let Some(ref rpr) = piece.rpr_xml {
                    out.push_str(rpr);
                }
                out.push_str(r#"<w:t xml:space="preserve">"#);
                out.push_str(&escape_xml_text(slice));
                out.push_str("</w:t></w:r>");
            }
        }
    }
}

/// The parts that change, with their new text, and the scan summary.
fn scan_docx_parts(
    parts: &DocxParts,
    library_items: &[Value],
    runtime: &CiteRuntime,
    options: &ScanDocumentOptions,
) -> Result<(Vec<(&'static str, String)>, ScanDocumentResult)> {
    let xml = parts.main.xml.as_str();
    let (groups, detected, bib_sdt) = detect_docx(parts);
    let cluster_refs: Vec<(usize, &str, &[ScannedCitationItem])> = detected
        .iter()
        .map(|c| (c.line, c.raw_marker.as_str(), c.items.as_slice()))
        .collect();

    let mut plan = resolve_detected_clusters(&cluster_refs, library_items);
    let matched_clusters = plan.cite_clusters.len();
    if matched_clusters == 0 {
        return Ok((
            Vec::new(),
            ScanDocumentResult {
                kind: ScanDocumentKind::Docx,
                output: String::new(),
                total_clusters: detected.len(),
                matched_clusters: 0,
                partial_clusters: plan.partial_clusters,
                unmatched_markers: plan.unmatched_markers,
                bibliography_inserted: false,
                used_placeholder: false,
                preview: plan.preview,
            },
        ));
    }

    let cluster_to_idx = &plan.cluster_to_idx;
    apply_link_details(&mut plan.cite_clusters, |idx| {
        match &detected[cluster_to_idx[idx]].source {
            DocxSpanSource::Link { link, note, .. } => Some((&link.target, *note)),
            _ => None,
        }
    });
    let only_links = plan
        .cluster_to_idx
        .iter()
        .all(|&idx| matches!(detected[idx].source, DocxSpanSource::Link { .. }));
    let (plan, citations_html, bib_entries_html) =
        format_resolved_doc_plan(plan, runtime, options, "doc-scanner-docx")?;

    let mut note_edits: HashMap<NoteKind, Vec<(usize, usize, String)>> = HashMap::new();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut group_markers: HashMap<usize, Vec<(usize, usize, String)>> = HashMap::new();

    for (cite_idx, &det_idx) in plan.cluster_to_idx.iter().enumerate() {
        let raw_html = citations_html
            .get(cite_idx)
            .map(String::as_str)
            .unwrap_or("")
            .trim();
        if raw_html.is_empty() {
            continue;
        }
        let u_items = &plan.cluster_universal_items[cite_idx];
        match &detected[det_idx].source {
            DocxSpanSource::Link { link, part, .. } => match part {
                None => edits.extend(link.edits(raw_html)),
                Some(kind) => note_edits
                    .entry(*kind)
                    .or_default()
                    .extend(link.edits(raw_html)),
            },
            DocxSpanSource::ExistingSdt {
                sdt_start,
                sdt_end,
                base_rpr,
            } => {
                let sdt_xml = build_docx_citation_sdt(u_items, raw_html, base_rpr.as_deref());
                edits.push((*sdt_start, *sdt_end, sdt_xml));
            }
            DocxSpanSource::RunGroupMarker {
                group_idx,
                logical_start,
                logical_end,
            } => {
                let base_rpr = groups[*group_idx]
                    .pieces
                    .iter()
                    .find(|p| *logical_start >= p.logical_start && *logical_start < p.logical_end)
                    .and_then(|p| p.rpr_xml.as_deref())
                    .and_then(strip_emphasis_from_rpr);
                let sdt_xml = build_docx_citation_sdt(u_items, raw_html, base_rpr.as_deref());
                group_markers.entry(*group_idx).or_default().push((
                    *logical_start,
                    *logical_end,
                    sdt_xml,
                ));
            }
        }
    }

    for (group_idx, mut markers) in group_markers {
        markers.sort_by_key(|m| m.0);
        let group = &groups[group_idx];
        let Some(first_m) = markers.first() else {
            continue;
        };
        let Some(last_m) = markers.last() else {
            continue;
        };
        let Some(first_piece_idx) = group.pieces.iter().position(|p| p.logical_end > first_m.0)
        else {
            continue;
        };
        let Some(last_piece_idx) = group
            .pieces
            .iter()
            .rposition(|p| p.logical_start < last_m.1)
        else {
            continue;
        };

        let xml_start = group.pieces[first_piece_idx].run_start;
        let xml_end = group.pieces[last_piece_idx].run_end;
        let span_logical_start = group.pieces[first_piece_idx].logical_start;
        let span_logical_end = group.pieces[last_piece_idx].logical_end;

        let mut rebuilt = String::new();
        let mut cursor = span_logical_start;
        for (m_start, m_end, sdt_xml) in markers {
            if m_start > cursor {
                emit_docx_gap_runs(group, cursor, m_start, &mut rebuilt);
            }
            rebuilt.push_str(&sdt_xml);
            cursor = m_end;
        }
        if cursor < span_logical_end {
            emit_docx_gap_runs(group, cursor, span_logical_end, &mut rebuilt);
        }
        edits.push((xml_start, xml_end, rebuilt));
    }

    let mut bibliography_inserted = false;
    let mut used_placeholder = false;
    if options.include_bibliography && !bib_entries_html.is_empty() {
        let bib_xml = build_docx_bibliography_sdt(&bib_entries_html);
        if let Some((bib_s, bib_e)) = bib_sdt {
            edits.push((bib_s, bib_e, bib_xml));
            used_placeholder = true;
            bibliography_inserted = true;
        } else if !only_links && let Some(insert_pos) = find_docx_body_bib_insert_pos(xml) {
            edits.push((insert_pos, insert_pos, bib_xml));
            bibliography_inserted = true;
        }
    } else if !options.include_bibliography
        && let Some((bib_s, bib_e)) = bib_sdt
    {
        edits.push((bib_s, bib_e, String::new()));
    }

    let mut changed = Vec::new();
    let note_parts = note_edits
        .into_iter()
        .filter_map(|(kind, edits)| Some((parts.get(Some(kind))?, edits)));
    for (part, edits) in std::iter::once((&parts.main, edits)).chain(note_parts) {
        let new_xml = apply_edits(&part.xml, edits);
        if new_xml != part.xml {
            changed.push((part.name, new_xml));
        }
    }

    Ok((
        changed,
        ScanDocumentResult {
            kind: ScanDocumentKind::Docx,
            output: String::new(),
            total_clusters: detected.len(),
            matched_clusters,
            partial_clusters: plan.partial_clusters,
            unmatched_markers: plan.unmatched_markers,
            bibliography_inserted,
            used_placeholder,
            preview: plan.preview,
        },
    ))
}

/// `xml` with each `(start, end, replacement)` applied; the ranges must not overlap.
fn apply_edits(xml: &str, mut edits: Vec<(usize, usize, String)>) -> String {
    edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut out = xml.to_owned();
    for (start, end, replacement) in edits {
        if start <= end
            && end <= out.len()
            && out.is_char_boundary(start)
            && out.is_char_boundary(end)
        {
            out.replace_range(start..end, &replacement);
        }
    }
    out
}

// -----------------------------------------------------------------------------
// Surgical OpenDocument (.odt) Engine
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct OdtTextPiece {
    xml_start: usize,
    xml_end: usize,
    span_open_tag: Option<String>,
    text: String,
    logical_start: usize,
    logical_end: usize,
}

#[derive(Debug, Clone)]
struct OdtRunGroup {
    pieces: Vec<OdtTextPiece>,
}

#[derive(Debug, Clone)]
enum OdtSpanSource {
    ExistingBookmark {
        start: usize,
        end: usize,
    },
    RunGroupMarker {
        group_idx: usize,
        logical_start: usize,
        logical_end: usize,
    },
    Link(OdtLink),
}

#[derive(Debug, Clone)]
struct OdtDetectedCluster {
    line: usize,
    raw_marker: String,
    items: Vec<ScannedCitationItem>,
    source: OdtSpanSource,
}

fn find_odt_office_text_range(xml: &str) -> Result<(usize, usize)> {
    let bytes = xml.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if !tag.is_close
            && !tag.is_self_closing
            && tag.name == "office:text"
            && let Some(end) = find_matching_xml_element_end(xml, i, "office:text")
        {
            let close_start = xml[i..end]
                .rfind("</office:text>")
                .map(|rel| i + rel)
                .unwrap_or(end);
            return Ok((tag.end, close_start));
        }
        i = tag.end;
    }
    Err(anyhow!("ODT content.xml is missing <office:text>"))
}

fn find_odt_bibliography_section(
    xml: &str,
    text_start: usize,
    text_end: usize,
) -> Option<(usize, usize)> {
    let bytes = xml.as_bytes();
    let mut i = text_start;
    while i < text_end {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if !tag.is_close
            && !tag.is_self_closing
            && tag.name == "text:section"
            && extract_xml_attr(&xml[tag.start..tag.end], "text:name").as_deref()
                == Some(ZN_BIBLIOGRAPHY_TAG)
        {
            let end = find_matching_xml_element_end(xml, i, "text:section").unwrap_or(tag.end);
            return Some((i, end));
        }
        i = tag.end;
    }
    None
}

fn find_odt_bookmark_end(
    xml: &str,
    search_start: usize,
    search_end: usize,
    name: &str,
) -> Option<usize> {
    let bytes = xml.as_bytes();
    let mut i = search_start;
    while i < search_end {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if !tag.is_close
            && tag.name == "text:bookmark-end"
            && extract_xml_attr(&xml[tag.start..tag.end], "text:name").as_deref() == Some(name)
        {
            let elem_end =
                find_matching_xml_element_end(xml, i, "text:bookmark-end").unwrap_or(tag.end);
            return Some(elem_end);
        }
        i = tag.end;
    }
    None
}

/// Every citation of an `.odt` in reading order.
fn detect_odt(
    xml: &str,
    styles: &OdtStyles,
) -> Result<(
    Vec<OdtRunGroup>,
    Vec<OdtDetectedCluster>,
    Option<(usize, usize)>,
)> {
    let (groups, clusters, bib_section) = parse_odt_clusters(xml)?;
    let range = find_odt_office_text_range(xml)?;
    let mut found: Vec<(usize, OdtDetectedCluster)> = clusters
        .into_iter()
        .map(|cluster| {
            let pos = match &cluster.source {
                OdtSpanSource::ExistingBookmark { start, .. } => *start,
                OdtSpanSource::RunGroupMarker {
                    group_idx,
                    logical_start,
                    ..
                } => groups[*group_idx]
                    .pieces
                    .iter()
                    .find(|p| p.logical_end > *logical_start)
                    .map_or(0, |p| p.xml_start),
                OdtSpanSource::Link(link) => link.pos,
            };
            (pos, cluster)
        })
        .collect();
    for link in links::odt_links(xml, range, bib_section, styles) {
        let cluster = OdtDetectedCluster {
            line: line_number_at(xml, link.pos),
            raw_marker: link.text(),
            items: link_target_items(&link.target),
            source: OdtSpanSource::Link(link.clone()),
        };
        found.push((link.pos, cluster));
    }
    found.sort_by_key(|(pos, _)| *pos);
    let clusters = found.into_iter().map(|(_, cluster)| cluster).collect();
    Ok((groups, clusters, bib_section))
}

fn parse_odt_clusters(
    xml: &str,
) -> Result<(
    Vec<OdtRunGroup>,
    Vec<OdtDetectedCluster>,
    Option<(usize, usize)>,
)> {
    let (text_start, text_end) = find_odt_office_text_range(xml)?;
    let bib_section = find_odt_bibliography_section(xml, text_start, text_end);

    let mut groups: Vec<OdtRunGroup> = Vec::new();
    let mut clusters: Vec<OdtDetectedCluster> = Vec::new();

    let bytes = xml.as_bytes();
    let mut i = text_start;
    while i < text_end {
        if let Some((bib_s, bib_e)) = bib_section
            && i >= bib_s
            && i < bib_e
        {
            i = bib_e;
            continue;
        }
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if !tag.is_close && !tag.is_self_closing {
            match tag.name {
                // Skip LibreOffice tracked deletions completely.
                "text:tracked-changes" | "draw:frame" | "office:annotation" => {
                    i = find_matching_xml_element_end(xml, i, tag.name).unwrap_or(tag.end);
                    continue;
                }
                "text:p" | "text:h" => {
                    let elem_end =
                        find_matching_xml_element_end(xml, i, tag.name).unwrap_or(tag.end);
                    let close_tag = format!("</{}>", tag.name);
                    let close_start = xml[i..elem_end]
                        .rfind(&close_tag)
                        .map(|rel| i + rel)
                        .unwrap_or(elem_end);
                    scan_odt_paragraph_children(
                        xml,
                        tag.end,
                        close_start,
                        &mut groups,
                        &mut clusters,
                    );
                    i = elem_end;
                    continue;
                }
                _ => {}
            }
        }
        i = tag.end;
    }

    Ok((groups, clusters, bib_section))
}

fn flush_odt_run_group(
    xml: &str,
    pending_pieces: &mut Vec<OdtTextPiece>,
    pending_logical: &mut String,
    groups: &mut Vec<OdtRunGroup>,
    clusters: &mut Vec<OdtDetectedCluster>,
) {
    if pending_pieces.is_empty() {
        pending_logical.clear();
        return;
    }
    let matches = scan_inline_markers_logical(pending_logical);
    if !matches.is_empty() {
        let group_idx = groups.len();
        let line_offset = pending_pieces.first().map_or(0, |p| p.xml_start);
        let line = line_number_at(xml, line_offset);
        for m in matches {
            clusters.push(OdtDetectedCluster {
                line,
                raw_marker: m.raw_marker,
                items: m.items,
                source: OdtSpanSource::RunGroupMarker {
                    group_idx,
                    logical_start: m.start,
                    logical_end: m.end,
                },
            });
        }
        groups.push(OdtRunGroup {
            pieces: std::mem::take(pending_pieces),
        });
        pending_logical.clear();
    } else {
        pending_pieces.clear();
        pending_logical.clear();
    }
}

fn scan_odt_paragraph_children(
    xml: &str,
    inner_start: usize,
    inner_end: usize,
    groups: &mut Vec<OdtRunGroup>,
    clusters: &mut Vec<OdtDetectedCluster>,
) {
    let bytes = xml.as_bytes();
    let mut i = inner_start;
    let mut pending_pieces: Vec<OdtTextPiece> = Vec::new();
    let mut pending_logical = String::new();

    while i < inner_end {
        if bytes[i] == b'<' {
            if let Some(after) = skip_xml_special(xml, i) {
                i = after;
                continue;
            }
            let Some(tag) = parse_xml_tag_at(xml, i) else {
                i += 1;
                continue;
            };
            if tag.is_close {
                break;
            }
            let elem_end = find_matching_xml_element_end(xml, i, tag.name).unwrap_or(tag.end);

            match tag.name {
                "text:bookmark-start" => {
                    flush_odt_run_group(
                        xml,
                        &mut pending_pieces,
                        &mut pending_logical,
                        groups,
                        clusters,
                    );
                    if let Some(bm_name) = extract_xml_attr(&xml[tag.start..tag.end], "text:name")
                        && bm_name.starts_with(ZN_CITE_TAG_PREFIX)
                        && let Some(u_items) = decode_zn_cite_href(&bm_name)
                        && let Some(bm_end) =
                            find_odt_bookmark_end(xml, elem_end, inner_end, &bm_name)
                    {
                        clusters.push(OdtDetectedCluster {
                            line: line_number_at(xml, i),
                            raw_marker: bm_name,
                            items: universal_to_scanned_items(&u_items),
                            source: OdtSpanSource::ExistingBookmark {
                                start: i,
                                end: bm_end,
                            },
                        });
                        i = bm_end;
                        continue;
                    }
                    i = elem_end;
                }
                "text:span" if !tag.is_self_closing => {
                    let close_start = xml[i..elem_end]
                        .rfind("</text:span>")
                        .map(|rel| i + rel)
                        .unwrap_or(elem_end);
                    let body = &xml[tag.end..close_start];
                    if !body.contains('<') {
                        let decoded = decode_html_entities(body);
                        let logical_start = pending_logical.len();
                        pending_logical.push_str(&decoded);
                        let logical_end = pending_logical.len();
                        pending_pieces.push(OdtTextPiece {
                            xml_start: i,
                            xml_end: elem_end,
                            span_open_tag: Some(xml[tag.start..tag.end].to_owned()),
                            text: decoded,
                            logical_start,
                            logical_end,
                        });
                    } else {
                        flush_odt_run_group(
                            xml,
                            &mut pending_pieces,
                            &mut pending_logical,
                            groups,
                            clusters,
                        );
                        scan_odt_paragraph_children(xml, tag.end, close_start, groups, clusters);
                    }
                    i = elem_end;
                }
                _ => {
                    flush_odt_run_group(
                        xml,
                        &mut pending_pieces,
                        &mut pending_logical,
                        groups,
                        clusters,
                    );
                    i = elem_end;
                }
            }
            continue;
        }

        // Plain text node inside `<text:p>` or `<text:h>`.
        let text_start = i;
        while i < inner_end && bytes[i] != b'<' {
            let ch_len = xml[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
        }
        let decoded = decode_html_entities(&xml[text_start..i]);
        let logical_start = pending_logical.len();
        pending_logical.push_str(&decoded);
        let logical_end = pending_logical.len();
        pending_pieces.push(OdtTextPiece {
            xml_start: text_start,
            xml_end: i,
            span_open_tag: None,
            text: decoded,
            logical_start,
            logical_end,
        });
    }

    flush_odt_run_group(
        xml,
        &mut pending_pieces,
        &mut pending_logical,
        groups,
        clusters,
    );
}

/// Convert `citeproc-rs` HTML into valid OpenDocument inline XML.
/// When `styled` is `true`, emits `<text:span text:style-name="ZnItalic|ZnBold|ZnSuper|ZnSub">`
/// referencing automatic styles injected into `<office:automatic-styles>`.
pub fn html_to_odt_inline(html: &str, styled: bool) -> String {
    let segments = parse_citeproc_html_segments(html.trim());
    let mut out = String::with_capacity(html.len() + 32);

    for seg in segments {
        if seg.line_break {
            out.push_str("<text:line-break/>");
            continue;
        }
        if seg.text.is_empty() {
            continue;
        }
        let escaped = escape_xml_text(&seg.text);
        if !styled {
            out.push_str(&escaped);
            continue;
        }
        let style_name = if seg.style.superscript {
            Some("ZnSuper")
        } else if seg.style.subscript {
            Some("ZnSub")
        } else if seg.style.italic && seg.style.bold {
            Some("ZnBoldItalic")
        } else if seg.style.italic {
            Some("ZnItalic")
        } else if seg.style.bold {
            Some("ZnBold")
        } else {
            None
        };
        if let Some(name) = style_name {
            out.push_str(&format!(
                r#"<text:span text:style-name="{name}">{escaped}</text:span>"#
            ));
        } else {
            out.push_str(&escaped);
        }
    }

    out
}

fn build_odt_citation_bookmark(
    seq: usize,
    universal_items: &[UniversalCiteItem],
    formatted_html: &str,
    styled: bool,
) -> String {
    let bm_name = encode_odt_bookmark_name(seq, universal_items);
    let escaped_name = escape_xml_attr(&bm_name);
    let inline = html_to_odt_inline(formatted_html, styled);
    format!(
        r#"<text:bookmark-start text:name="{escaped_name}"/>{inline}<text:bookmark-end text:name="{escaped_name}"/>"#
    )
}

fn build_odt_bibliography_section(entries_html: &[String], styled: bool) -> String {
    let mut body = if styled {
        String::from(
            r#"<text:p><text:span text:style-name="ZnBold">References</text:span></text:p>"#,
        )
    } else {
        String::from("<text:p>References</text:p>")
    };
    for entry in entries_html {
        let inline = html_to_odt_inline(entry, styled);
        if !inline.is_empty() {
            body.push_str("<text:p>");
            body.push_str(&inline);
            body.push_str("</text:p>");
        }
    }
    format!(r#"<text:section text:name="{ZN_BIBLIOGRAPHY_TAG}">{body}</text:section>"#)
}

fn emit_odt_gap_text(group: &OdtRunGroup, gap_start: usize, gap_end: usize, out: &mut String) {
    if gap_start >= gap_end {
        return;
    }
    for piece in &group.pieces {
        let seg_start = gap_start.max(piece.logical_start);
        let seg_end = gap_end.min(piece.logical_end);
        if seg_start < seg_end {
            let local_start = seg_start - piece.logical_start;
            let local_end = seg_end - piece.logical_start;
            if let Some(slice) = piece.text.get(local_start..local_end) {
                if let Some(ref open_tag) = piece.span_open_tag {
                    out.push_str(open_tag);
                    out.push_str(&escape_xml_text(slice));
                    out.push_str("</text:span>");
                } else {
                    out.push_str(&escape_xml_text(slice));
                }
            }
        }
    }
}

fn ensure_odt_automatic_styles(xml: &str) -> String {
    const STYLE_DEFS: &[(&str, &str)] = &[
        (
            "ZnItalic",
            r#"<style:style style:name="ZnItalic" style:family="text"><style:text-properties fo:font-style="italic"/></style:style>"#,
        ),
        (
            "ZnBold",
            r#"<style:style style:name="ZnBold" style:family="text"><style:text-properties fo:font-weight="bold"/></style:style>"#,
        ),
        (
            "ZnBoldItalic",
            r#"<style:style style:name="ZnBoldItalic" style:family="text"><style:text-properties fo:font-weight="bold" fo:font-style="italic"/></style:style>"#,
        ),
        (
            "ZnSuper",
            r#"<style:style style:name="ZnSuper" style:family="text"><style:text-properties style:text-position="super 58%"/></style:style>"#,
        ),
        (
            "ZnSub",
            r#"<style:style style:name="ZnSub" style:family="text"><style:text-properties style:text-position="sub 58%"/></style:style>"#,
        ),
    ];

    let mut missing = String::new();
    for &(name, def) in STYLE_DEFS {
        let used_needle = format!(r#"text:style-name="{name}""#);
        let def_needle = format!(r#"style:name="{name}""#);
        if xml.contains(&used_needle) && !xml.contains(&def_needle) {
            missing.push_str(def);
        }
    }
    add_odt_automatic_styles(xml.to_owned(), &missing)
}

/// `xml` with `definitions` added to its automatic styles.
fn add_odt_automatic_styles(mut xml: String, definitions: &str) -> String {
    const EMPTY: &str = "<office:automatic-styles/>";
    if definitions.is_empty() {
        return xml;
    }
    let whole = format!("<office:automatic-styles>{definitions}</office:automatic-styles>");
    if let Some(close) = xml.find("</office:automatic-styles>") {
        xml.insert_str(close, definitions);
    } else if let Some(at) = xml.find(EMPTY) {
        xml.replace_range(at..at + EMPTY.len(), &whole);
    } else if let Some(body) = xml.find("<office:body") {
        xml.insert_str(body, &whole);
    }
    xml
}

fn scan_odt_content_xml(
    xml: &str,
    library_items: &[Value],
    runtime: &CiteRuntime,
    options: &ScanDocumentOptions,
) -> Result<(String, ScanDocumentResult)> {
    let (_, text_end) = find_odt_office_text_range(xml)?;
    let mut styles = OdtStyles::read(xml);
    let (groups, detected, bib_section) = detect_odt(xml, &styles)?;
    let cluster_refs: Vec<(usize, &str, &[ScannedCitationItem])> = detected
        .iter()
        .map(|c| (c.line, c.raw_marker.as_str(), c.items.as_slice()))
        .collect();

    let mut plan = resolve_detected_clusters(&cluster_refs, library_items);
    let matched_clusters = plan.cite_clusters.len();
    if matched_clusters == 0 {
        return Ok((
            xml.to_owned(),
            ScanDocumentResult {
                kind: ScanDocumentKind::Odt,
                output: String::new(),
                total_clusters: detected.len(),
                matched_clusters: 0,
                partial_clusters: plan.partial_clusters,
                unmatched_markers: plan.unmatched_markers,
                bibliography_inserted: false,
                used_placeholder: false,
                preview: plan.preview,
            },
        ));
    }

    let cluster_to_idx = &plan.cluster_to_idx;
    apply_link_details(&mut plan.cite_clusters, |idx| {
        match &detected[cluster_to_idx[idx]].source {
            OdtSpanSource::Link(link) => Some((&link.target, link.note)),
            _ => None,
        }
    });
    let only_links = plan
        .cluster_to_idx
        .iter()
        .all(|&idx| matches!(detected[idx].source, OdtSpanSource::Link(_)));
    let (plan, citations_html, bib_entries_html) =
        format_resolved_doc_plan(plan, runtime, options, "doc-scanner-odt")?;

    let supports_styles = xml.contains("xmlns:style=") && xml.contains("xmlns:fo=");

    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut group_markers: HashMap<usize, Vec<(usize, usize, String)>> = HashMap::new();

    for (cite_idx, &det_idx) in plan.cluster_to_idx.iter().enumerate() {
        let raw_html = citations_html
            .get(cite_idx)
            .map(String::as_str)
            .unwrap_or("")
            .trim();
        if raw_html.is_empty() {
            continue;
        }
        if let OdtSpanSource::Link(link) = &detected[det_idx].source {
            edits.extend(link.edits(raw_html, &mut styles, supports_styles));
            continue;
        }
        let u_items = &plan.cluster_universal_items[cite_idx];
        let replacement =
            build_odt_citation_bookmark(cite_idx + 1, u_items, raw_html, supports_styles);

        match &detected[det_idx].source {
            OdtSpanSource::Link(_) => {}
            OdtSpanSource::ExistingBookmark { start, end } => {
                edits.push((*start, *end, replacement));
            }
            OdtSpanSource::RunGroupMarker {
                group_idx,
                logical_start,
                logical_end,
            } => {
                group_markers.entry(*group_idx).or_default().push((
                    *logical_start,
                    *logical_end,
                    replacement,
                ));
            }
        }
    }

    for (group_idx, mut markers) in group_markers {
        markers.sort_by_key(|m| m.0);
        let group = &groups[group_idx];
        let Some(first_m) = markers.first() else {
            continue;
        };
        let Some(last_m) = markers.last() else {
            continue;
        };
        let Some(first_piece_idx) = group.pieces.iter().position(|p| p.logical_end > first_m.0)
        else {
            continue;
        };
        let Some(last_piece_idx) = group
            .pieces
            .iter()
            .rposition(|p| p.logical_start < last_m.1)
        else {
            continue;
        };

        let xml_start = group.pieces[first_piece_idx].xml_start;
        let xml_end = group.pieces[last_piece_idx].xml_end;
        let span_logical_start = group.pieces[first_piece_idx].logical_start;
        let span_logical_end = group.pieces[last_piece_idx].logical_end;

        let mut rebuilt = String::new();
        let mut cursor = span_logical_start;
        for (m_start, m_end, bm_xml) in markers {
            if m_start > cursor {
                emit_odt_gap_text(group, cursor, m_start, &mut rebuilt);
            }
            rebuilt.push_str(&bm_xml);
            cursor = m_end;
        }
        if cursor < span_logical_end {
            emit_odt_gap_text(group, cursor, span_logical_end, &mut rebuilt);
        }
        edits.push((xml_start, xml_end, rebuilt));
    }

    let mut bibliography_inserted = false;
    let mut used_placeholder = false;
    if options.include_bibliography && !bib_entries_html.is_empty() {
        let bib_xml = build_odt_bibliography_section(&bib_entries_html, supports_styles);
        if let Some((bib_s, bib_e)) = bib_section {
            edits.push((bib_s, bib_e, bib_xml));
            used_placeholder = true;
            bibliography_inserted = true;
        } else if !only_links {
            edits.push((text_end, text_end, bib_xml));
            bibliography_inserted = true;
        }
    } else if !options.include_bibliography
        && let Some((bib_s, bib_e)) = bib_section
    {
        edits.push((bib_s, bib_e, String::new()));
    }

    let mut out_xml = apply_edits(xml, edits);
    if supports_styles {
        out_xml = ensure_odt_automatic_styles(&out_xml);
        out_xml = add_odt_automatic_styles(out_xml, &styles.added);
    }

    Ok((
        out_xml,
        ScanDocumentResult {
            kind: ScanDocumentKind::Odt,
            output: String::new(),
            total_clusters: detected.len(),
            matched_clusters,
            partial_clusters: plan.partial_clusters,
            unmatched_markers: plan.unmatched_markers,
            bibliography_inserted,
            used_placeholder,
            preview: plan.preview,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_library() -> Vec<Value> {
        vec![
            json!({
                "key": "SMITH26",
                "citationKey": "smith2026",
                "itemType": "journalArticle",
                "title": "Surgical precision in clinical trials",
                "creators": [
                    { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }
                ],
                "publicationTitle": "The Lancet",
                "volume": "407",
                "pages": "10-20",
                "date": "2026"
            }),
            json!({
                "key": "JONES25",
                "citationKey": "jones2025",
                "itemType": "book",
                "title": "Modern Biostatistics",
                "creators": [
                    { "creatorType": "author", "firstName": "Alan", "lastName": "Jones" }
                ],
                "publisher": "Cambridge University Press",
                "date": "2025"
            }),
            json!({
                "key": "DELETED20",
                "citationKey": "deleted2020",
                "itemType": "journalArticle",
                "title": "Deleted citation that must be ignored",
                "creators": [
                    { "creatorType": "author", "firstName": "Ghost", "lastName": "Author" }
                ],
                "publicationTitle": "BMJ",
                "date": "2020"
            }),
        ]
    }

    fn build_test_docx(document_xml: &str, comments_xml: &str) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer
            .start_file("[Content_Types].xml", opts)
            .expect("content types");
        writer
            .write_all(
                b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"/>",
            )
            .expect("write content types");
        writer
            .start_file("word/comments.xml", opts)
            .expect("comments");
        writer
            .write_all(comments_xml.as_bytes())
            .expect("write comments");
        writer
            .start_file(DOCX_MAIN_XML, opts)
            .expect("document.xml");
        writer
            .write_all(document_xml.as_bytes())
            .expect("write document.xml");
        writer.finish().expect("finish docx").into_inner()
    }

    fn build_test_odt(content_xml: &str, styles_xml: &str) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer
            .start_file(ODT_MIMETYPE_ENTRY, stored)
            .expect("mimetype");
        writer
            .write_all(b"application/vnd.oasis.opendocument.text")
            .expect("write mimetype");
        writer
            .start_file("styles.xml", deflated)
            .expect("styles.xml");
        writer
            .write_all(styles_xml.as_bytes())
            .expect("write styles");
        writer
            .start_file(ODT_CONTENT_XML, deflated)
            .expect("content.xml");
        writer
            .write_all(content_xml.as_bytes())
            .expect("write content");
        writer.finish().expect("finish odt").into_inner()
    }

    #[test]
    fn docx_surgical_scan_ignores_track_changes_coalesces_runs_preserves_parts_and_rescans() {
        let rt = CiteRuntime::new();
        let lib = sample_library();
        let comments = r#"<?xml version="1.0" encoding="UTF-8"?><w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="1"><w:p><w:r><w:t>Reviewer note</w:t></w:r></w:p></w:comment></w:comments>"#;

        let doc_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>First claim [@smith</w:t></w:r><w:proofErr w:type="spellStart"/><w:r><w:t>2026]</w:t></w:r><w:proofErr w:type="spellEnd"/><w:del w:id="9"><w:r><w:delText>[@deleted2020]</w:delText></w:r><w:r><w:t>[@deleted2020]</w:t></w:r></w:del><w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"<w:p><w:ins w:id="10"><w:r><w:t>Second claim {Jones, 2025 #jones2025}.</w:t></w:r></w:ins></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="12240" w:h="15840"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );

        let docx_bytes = build_test_docx(doc_xml, comments);
        let apa_opts = ScanDocumentOptions {
            style_id: "apa".into(),
            locale: Some("en-US".into()),
            kind: Some(ScanDocumentKind::Docx),
            include_bibliography: true,
        };

        // Pass 1: Scan in APA.
        let (out1, res1) =
            scan_docx_bytes(&docx_bytes, &lib, &rt, &apa_opts).expect("docx APA scan");
        assert_eq!(res1.kind, ScanDocumentKind::Docx);
        assert_eq!(
            res1.total_clusters, 2,
            "deleted citation must not be counted"
        );
        assert_eq!(res1.matched_clusters, 2);
        assert!(res1.unmatched_markers.is_empty());
        assert!(res1.bibliography_inserted);

        let xml1 = read_zip_entry_utf8(&out1, DOCX_MAIN_XML).expect("read xml1");
        let comments1 = read_zip_entry_utf8(&out1, "word/comments.xml").expect("read comments1");
        assert_eq!(
            comments1, comments,
            "word/comments.xml must survive byte-for-byte"
        );

        // Track Changes `<w:del>` preserved untouched and never counted/formatted.
        assert!(xml1.contains(r#"<w:del w:id="9">"#), "xml1: {xml1}");
        assert!(xml1.contains("[@deleted2020]"), "xml1: {xml1}");
        assert!(
            !xml1.contains("Deleted citation that must be ignored"),
            "deleted citation must not enter bibliography: {xml1}"
        );
        // `<w:ins>` wrapper preserved around second citation.
        assert!(xml1.contains(r#"<w:ins w:id="10">"#), "xml1: {xml1}");
        // Formatted citations wrapped in `<w:sdt>` with `zn-cite:` tags.
        assert!(xml1.contains("Smith, 2026"), "xml1: {xml1}");
        assert!(xml1.contains("Jones, 2025"), "xml1: {xml1}");
        assert!(
            xml1.contains(r#"<w:tag w:val="zn-cite:v1:smith2026"#),
            "xml1: {xml1}"
        );
        assert!(
            xml1.contains(r#"<w:tag w:val="zn-bibliography"/>"#),
            "xml1: {xml1}"
        );
        // Bibliography inserted BEFORE `<w:sectPr>`.
        let bib_pos = xml1.find("zn-bibliography").expect("bib sdt");
        let sect_pos = xml1.find("<w:sectPr>").expect("sectPr preserved");
        assert!(
            bib_pos < sect_pos,
            "bibliography must precede <w:sectPr>: {xml1}"
        );

        // Pass 2: Reverse the two `<w:p>` paragraphs and re-scan in Vancouver!
        let p1_start = xml1.find("<w:p>").expect("p1 start");
        let p1_end = find_matching_xml_element_end(&xml1, p1_start, "w:p").expect("p1 end");
        let p2_start = xml1[p1_end..].find("<w:p>").expect("p2 start") + p1_end;
        let p2_end = find_matching_xml_element_end(&xml1, p2_start, "w:p").expect("p2 end");
        let reordered_xml = format!(
            "{}{}{}{}",
            &xml1[..p1_start],
            &xml1[p2_start..p2_end],
            &xml1[p1_start..p1_end],
            &xml1[p2_end..]
        );
        let reordered_docx = build_test_docx(&reordered_xml, comments);
        let van_opts = ScanDocumentOptions {
            style_id: "vancouver".into(),
            locale: Some("en-US".into()),
            kind: Some(ScanDocumentKind::Docx),
            include_bibliography: true,
        };

        let (out2, res2) = scan_docx_bytes(&reordered_docx, &lib, &rt, &van_opts)
            .expect("docx Vancouver rescan");
        assert_eq!(res2.total_clusters, 2);
        assert_eq!(res2.matched_clusters, 2);
        assert!(res2.bibliography_inserted);
        assert!(
            res2.used_placeholder,
            "existing zn-bibliography SDT must be replaced in-place"
        );

        let xml2 = read_zip_entry_utf8(&out2, DOCX_MAIN_XML).expect("read xml2");
        assert_eq!(
            xml2.matches("zn-bibliography").count(),
            1,
            "must not duplicate bibliography SDT: {xml2}"
        );
        assert!(
            xml2.contains("(1)") && xml2.contains("(2)"),
            "expected Vancouver numbering: {xml2}"
        );
        // In new order, Jones is (1) and Smith is (2) inside the Vancouver bibliography.
        let bib2_pos = xml2.find("zn-bibliography").expect("bib2");
        let bib2 = &xml2[bib2_pos..];
        let j_pos = bib2.find("Modern Biostatistics").expect("Jones in bib");
        let s_pos = bib2
            .find("Surgical precision in clinical trials")
            .expect("Smith in bib");
        assert!(
            j_pos < s_pos,
            "expected Jones before Smith after reorder: {bib2}"
        );
        assert!(xml2.contains("<w:sectPr><w:pgSz w:w=\"12240\" w:h=\"15840\"/></w:sectPr>"));
    }

    #[test]
    fn odt_surgical_scan_preserves_mimetype_styles_skips_tracked_changes_and_rescans() {
        let rt = CiteRuntime::new();
        let lib = sample_library();
        let styles_xml = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"/>"#;

        let content_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0">"#,
            r#"<office:automatic-styles/>"#,
            r#"<office:body><office:text>"#,
            r#"<text:tracked-changes><text:changed-region><text:deletion><text:p>Removed [@deleted2020].</text:p></text:deletion></text:changed-region></text:tracked-changes>"#,
            r#"<text:p>First claim [@smith2026].</text:p>"#,
            r#"<text:p>Second claim <text:span text:style-name="T1">{Jones, 2025 </text:span><text:span text:style-name="T1">#jones2025}</text:span>.</text:p>"#,
            r#"</office:text></office:body></office:document-content>"#,
        );

        let odt_bytes = build_test_odt(content_xml, styles_xml);
        let apa_opts = ScanDocumentOptions {
            style_id: "apa".into(),
            locale: Some("en-US".into()),
            kind: Some(ScanDocumentKind::Odt),
            include_bibliography: true,
        };

        // Pass 1: Scan in APA.
        let (out1, res1) =
            scan_odt_bytes(&odt_bytes, &lib, &rt, &apa_opts).expect("odt APA scan");
        assert_eq!(res1.kind, ScanDocumentKind::Odt);
        assert_eq!(
            res1.total_clusters, 2,
            "tracked-changes deletion must be ignored"
        );
        assert_eq!(res1.matched_clusters, 2);
        assert!(res1.bibliography_inserted);

        // Verify `mimetype` is entry 0 and Stored uncompressed, and `styles.xml` is untouched.
        {
            let mut archive = ZipArchive::new(Cursor::new(&out1)).expect("reopen odt");
            assert_eq!(
                archive.name_for_index(0).and_then(Result::ok).as_deref(),
                Some(ODT_MIMETYPE_ENTRY)
            );
            let m = archive.by_index_raw(0).expect("mimetype raw");
            assert_eq!(m.compression(), CompressionMethod::Stored);
        }
        assert_eq!(
            read_zip_entry_utf8(&out1, "styles.xml").expect("styles.xml"),
            styles_xml
        );

        let xml1 = read_zip_entry_utf8(&out1, ODT_CONTENT_XML).expect("read content1");
        assert!(xml1.contains("Smith, 2026"), "xml1: {xml1}");
        assert!(xml1.contains("Jones, 2025"), "xml1: {xml1}");
        assert!(
            xml1.contains(r#"text:bookmark-start text:name="zn-cite:1:v1:smith2026"#),
            "xml1: {xml1}"
        );
        assert!(
            xml1.contains(r#"<text:section text:name="zn-bibliography">"#),
            "xml1: {xml1}"
        );
        assert!(
            !xml1.contains("Deleted citation that must be ignored"),
            "deleted citation must not appear in bibliography: {xml1}"
        );

        // Pass 2: Reverse paragraphs and re-scan in Vancouver.
        let tc_end = xml1
            .find("</text:tracked-changes>")
            .expect("tracked-changes end")
            + "</text:tracked-changes>".len();
        let p1_start = xml1[tc_end..].find("<text:p>").expect("p1 start") + tc_end;
        let p1_end = find_matching_xml_element_end(&xml1, p1_start, "text:p").expect("p1 end");
        let p2_start = xml1[p1_end..].find("<text:p>").expect("p2 start") + p1_end;
        let p2_end = find_matching_xml_element_end(&xml1, p2_start, "text:p").expect("p2 end");
        let reordered_xml = format!(
            "{}{}{}{}",
            &xml1[..p1_start],
            &xml1[p2_start..p2_end],
            &xml1[p1_start..p1_end],
            &xml1[p2_end..]
        );
        let reordered_odt = build_test_odt(&reordered_xml, styles_xml);
        let van_opts = ScanDocumentOptions {
            style_id: "vancouver".into(),
            locale: Some("en-US".into()),
            kind: Some(ScanDocumentKind::Odt),
            include_bibliography: true,
        };

        let (out2, res2) =
            scan_odt_bytes(&reordered_odt, &lib, &rt, &van_opts).expect("odt Vancouver rescan");
        assert_eq!(res2.total_clusters, 2);
        assert_eq!(res2.matched_clusters, 2);
        assert!(
            res2.used_placeholder,
            "existing zn-bibliography section replaced in-place"
        );

        let xml2 = read_zip_entry_utf8(&out2, ODT_CONTENT_XML).expect("read content2");
        assert_eq!(
            xml2.matches(r#"text:name="zn-bibliography""#).count(),
            1,
            "must not duplicate bibliography section: {xml2}"
        );
        let bib2_pos = xml2.find(r#"text:name="zn-bibliography""#).expect("bib2");
        let bib2 = &xml2[bib2_pos..];
        let j_pos = bib2.find("Modern Biostatistics").expect("Jones in bib");
        let s_pos = bib2
            .find("Surgical precision in clinical trials")
            .expect("Smith in bib");
        assert!(
            j_pos < s_pos,
            "expected Jones before Smith after reorder: {bib2}"
        );
    }
}
