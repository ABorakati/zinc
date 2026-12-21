//! Persistent per-document citation sessions: Zotero's word-processor model, where one
//! `CSL.Engine` lives as long as the document and each edit sends only the changed citation
//! cluster with the clusters before and after it (`processCitationCluster(citation, pre, post)`).
//! The engine answers with just the clusters whose text changed (renumbering, ibid./subsequent
//! forms and disambiguation included).
//!
//! Backends, chosen when a session is opened:
//! - `citeproc-js` on the desktop Static Hermes sidecar worker (`shermes_worker`)
//!   or the browser page's JS engine (`cite_session_web`), both running `js/citeproc_session.js`;
//! - `citeproc-rs` via a persistent [`citeproc::ZincDocSession`] kept per document in Rust;
//! - otherwise (Hayagriva, citeproc-js missing, an old page script without session support, or a
//!   fallback after a persistent `citeproc-rs` session fails) a session kept here in Rust that
//!   re-formats the whole document with [`CiteRuntime::format_document`] and returns the
//!   difference, so callers see one API.
//!
//! Sessions are keyed by [`CiteSessionKey`] (document + style + locale + output format) and
//! evicted least-recently-used beyond [`DEFAULT_SESSION_CAP`]; the Static Hermes worker also drops
//! sessions under memory pressure. A request for a session that is gone fails with an error
//! for which [`session_error_kind`] returns [`CiteSessionErrorKind::Missing`]; the caller then
//! re-opens the session with the whole document.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, citeproc_failure_falls_back,
    cluster_to_citeproc_rs_input, format_citeproc_rs_bibliography, format_citeproc_rs_html,
    guard_citeproc_rs, items_to_citeproc_rs_map,
};

/// Session glue shared by the Static Hermes worker and the browser page (after `citeproc_helpers.js`).
pub const CITEPROC_SESSION_JS: &str = include_str!("../js/citeproc_session.js");

/// Most documents kept open at once (each citeproc-js session holds its own `CSL.Engine`).
pub const DEFAULT_SESSION_CAP: usize = 4;

/// Identifies one document's session. Opening the same document with another style, locale or
/// output format is a different session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CiteSessionKey {
    pub doc_id: String,
    pub style_id: String,
    /// `None`: the style's default locale.
    pub locale: Option<String>,
    pub format: CiteOutputFormat,
}

impl CiteSessionKey {
    pub fn new(
        doc_id: &str,
        style_id: &str,
        locale: Option<&str>,
        format: CiteOutputFormat,
    ) -> Self {
        Self {
            doc_id: doc_id.to_owned(),
            style_id: style_id.to_owned(),
            locale: locale.map(str::to_owned).filter(|l| !l.is_empty()),
            format,
        }
    }

    fn as_string(&self) -> String {
        // An inline CSL style can be hundreds of KB; the key travels with every request.
        let style = if self.style_id.len() > 128 {
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in self.style_id.bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            format!("xml:{}:{h:016x}", self.style_id.len())
        } else {
            self.style_id.clone()
        };
        format!(
            "{}\u{1f}{}\u{1f}{}\u{1f}{}",
            self.doc_id,
            style,
            self.locale.as_deref().unwrap_or(""),
            self.format.as_str()
        )
    }
}

/// One cited item inside a cluster (CSL citation-item fields).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CiteClusterItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    #[serde(default, rename = "suppress-author", skip_serializing_if = "is_false")]
    pub suppress_author: bool,
    #[serde(default, rename = "author-only", skip_serializing_if = "is_false")]
    pub author_only: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A citation cluster (one Word citation field).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiteCluster {
    /// Stable citation id (Zotero's `citationID`).
    pub id: String,
    pub items: Vec<CiteClusterItem>,
    /// Footnote number for note styles; `None` numbers the citeable clusters 1, 2, 3, ... as
    /// [`CiteRuntime::format_document`] does. Ignored by in-text styles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_index: Option<u32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub unsorted: bool,
}

impl CiteCluster {
    /// A cluster of plain item ids (no locators).
    pub fn from_ids(id: impl Into<String>, item_ids: &[String]) -> Self {
        Self {
            id: id.into(),
            items: item_ids
                .iter()
                .map(|i| CiteClusterItem {
                    id: i.clone(),
                    ..Default::default()
                })
                .collect(),
            note_index: None,
            unsorted: false,
        }
    }
}

/// `(citation id, note index)`: one entry of the `pre` / `post` context lists (note index 0 for
/// in-text styles), as `processCitationCluster` takes them.
pub type ClusterRef = (String, u32);

/// A cluster whose formatted text changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClusterChange {
    /// Position of the cluster in the document after the update.
    pub index: usize,
    pub id: String,
    pub text: String,
}

/// One bibliography entry: the item ids it shows (several for a collapsed entry) and its text in
/// the session's output format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BibliographyEntry {
    pub ids: Vec<String>,
    pub html: String,
    /// The spaces the engine's plain-text output ends this entry with ("...1321. " for a style
    /// whose last suffix is ". "). HTML cannot tell them from layout whitespace, so a word
    /// processor takes the entry's ending from here and never from the HTML's indentation.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trailing: String,
}

/// The bibliography entry by entry, with the style's layout settings as citeproc-js reports them
/// (`hangingindent`, `second-field-align`, `linespacing`, `entryspacing`, `maxoffset`): what a
/// word processor needs for the bibliography editor and the Bibliography paragraph style.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BibliographyDetail {
    pub entries: Vec<BibliographyEntry>,
    #[serde(default)]
    pub params: Value,
}

/// Result of a session operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiteSessionUpdate {
    pub engine_used: CiteRuntimeEngine,
    /// Clusters whose text changed (all clusters after `session_open`).
    pub changes: Vec<ClusterChange>,
    /// Citation ids no longer in the document.
    pub removed: Vec<String>,
    /// Every cluster's text in document order (`session_open` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citations: Option<Vec<String>>,
    /// Present when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bibliography: Option<String>,
    /// The same bibliography entry by entry, when requested and the engine reports entries
    /// (citeproc-js and citeproc-rs do; Hayagriva does not).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bibliography_detail: Option<BibliographyDetail>,
    /// The engine re-formatted the whole document (an edit citeproc-js cannot apply
    /// incrementally, changed item data, or a backend without incremental support).
    pub rebuilt: bool,
    /// Clusters in the document after the update.
    pub citation_count: usize,
}

/// What a word processor needs to know about a style before it formats anything: whether
/// citations go in notes, whether there is a bibliography, and the locale it will run with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiteStyleSummary {
    /// `"note"` or `"in-text"` (of the independent style a dependent one points to).
    pub class: String,
    pub title: String,
    pub has_bibliography: bool,
    /// The style numbers its citations (`citation-number`).
    pub numbered: bool,
    /// The style's own default locale (a dependent style's, else its parent's), if any.
    pub default_locale: Option<String>,
    /// The locale a session with this style and the requested locale runs with.
    pub locale: String,
}

fn xml_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}"))?;
    let end = start + xml[start..].find('>')?;
    let head = &xml[start..end];
    let pat = format!("{attr}=\"");
    let at = head.find(&pat)? + pat.len();
    let len = head[at..].find('"')?;
    Some(head[at..at + len].to_owned())
}

fn xml_title(xml: &str) -> Option<String> {
    let info = xml.find("<info")?;
    let rest = &xml[info..];
    let open = rest.find("<title")?;
    let body = &rest[open..];
    let gt = body.find('>')?;
    let close = body.find("</title>")?;
    (gt < close).then(|| {
        body[gt + 1..close]
            .trim()
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    })
}

impl CiteRuntime {
    /// Class, title, bibliography and locale of a style (an id, or raw CSL XML), resolved the
    /// way a document session resolves it (a dependent style runs as its independent parent).
    pub fn style_summary(&self, style_id: &str, locale: Option<&str>) -> Result<CiteStyleSummary> {
        self.style_summary_and_xml(style_id, locale)
            .map(|(summary, _)| summary)
    }

    /// Same as [`CiteRuntime::style_summary`], also returning the resolved CSL XML from this
    /// runtime's in-memory `StyleRegistry` without re-scanning style directories on disk.
    pub fn style_summary_and_xml(
        &self,
        style_id: &str,
        locale: Option<&str>,
    ) -> Result<(CiteStyleSummary, String)> {
        let (xml, default_locale) = self.styles.resolve_style(style_id)?;
        let style_tag_default = xml_attr(&xml, "style", "default-locale");
        let class = match xml_attr(&xml, "style", "class").as_deref() {
            Some("note") => "note",
            _ => "in-text",
        };
        let locale = locale
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| default_locale.clone());
        let summary = CiteStyleSummary {
            class: class.to_owned(),
            title: xml_title(&xml).unwrap_or_else(|| style_id.to_owned()),
            has_bibliography: xml.contains("<bibliography"),
            numbered: xml.contains("citation-number"),
            default_locale: if style_tag_default.is_some() || default_locale != "en-US" {
                Some(default_locale)
            } else {
                None
            },
            locale,
        };
        Ok((summary, xml))
    }
}

/// Why a session request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CiteSessionErrorKind {
    /// No session for the key (never opened, closed, or evicted): re-open it.
    Missing,
    /// The request names citations the session does not know (client and session out of
    /// sync); the session was dropped: re-open it.
    Stale,
    /// Malformed request.
    Bad,
}

/// Classify an error returned by a session method (`None`: a formatting failure).
pub fn session_error_kind(err: &anyhow::Error) -> Option<CiteSessionErrorKind> {
    let msg = format!("{err:#}");
    if msg.contains("ZN_SESSION_MISSING") {
        Some(CiteSessionErrorKind::Missing)
    } else if msg.contains("ZN_SESSION_STALE") {
        Some(CiteSessionErrorKind::Stale)
    } else if msg.contains("ZN_SESSION_BAD") {
        Some(CiteSessionErrorKind::Bad)
    } else {
        None
    }
}

fn missing() -> anyhow::Error {
    anyhow!("ZN_SESSION_MISSING: no citation session for this document")
}

/// Raw result shape of `__znSession` (and the Rust fallback).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct JsSessionOut {
    #[serde(default)]
    pub changes: Vec<ClusterChange>,
    #[serde(default)]
    pub removed: Vec<String>,
    #[serde(default)]
    pub citations: Option<Vec<String>>,
    #[serde(default)]
    pub bibliography: Option<String>,
    #[serde(default)]
    pub bibliography_detail: Option<BibliographyDetail>,
    #[serde(default)]
    pub rebuilt: bool,
    #[serde(default)]
    pub citation_count: usize,
}

impl JsSessionOut {
    fn into_update(self, engine_used: CiteRuntimeEngine) -> CiteSessionUpdate {
        CiteSessionUpdate {
            engine_used,
            changes: self.changes,
            removed: self.removed,
            citations: self.citations,
            bibliography: self.bibliography,
            bibliography_detail: self.bibliography_detail,
            rebuilt: self.rebuilt,
            citation_count: self.citation_count,
        }
    }
}

/// A persistent citeproc-rs document session that keeps one [`citeproc::ZincDocSession`] alive
/// across edits instead of rebuilding the whole document on every change.
struct RsSession {
    session: citeproc::ZincDocSession,
    items: Vec<Value>,
    known_item_ids: HashSet<String>,
    clusters: Vec<CiteCluster>,
    /// Item ids listed in the bibliography without being cited.
    uncited: Vec<String>,
    format: CiteOutputFormat,
    texts: HashMap<String, String>,
    bibliography: String,
    bibliography_detail: Option<BibliographyDetail>,
    /// True after an edit that did not request a bibliography, so `session_bibliography` fetches a
    /// fresh one from `ZincDocSession::bibliography` on demand.
    bibliography_dirty: bool,
    /// Set once a fork error or panic drops this session and switches the document to
    /// `Backend::Full`, so any concurrent caller waiting on the mutex never touches the dead session.
    failed: bool,
}

/// A session formatted by re-running [`CiteRuntime::format_document`] (no incremental engine).
#[derive(Debug, Clone)]
struct FullSession {
    engine: CiteRuntimeEngine,
    items: Vec<Value>,
    clusters: Vec<CiteCluster>,
    /// Item ids listed in the bibliography without being cited.
    uncited: Vec<String>,
    texts: HashMap<String, String>,
    bibliography: String,
    bibliography_detail: Option<BibliographyDetail>,
}

#[derive(Clone)]
enum Backend {
    /// Lives in the JS engine (Static Hermes worker or browser page).
    Js,
    /// Persistent citeproc-rs session; the mutex serializes edits on one document.
    Rs(Arc<Mutex<RsSession>>),
    /// Kept here. The mutex serializes operations on one document: each holds it across its
    /// whole format pass, so concurrent edits apply one after the other instead of the later
    /// write-back dropping the earlier edit.
    Full(Arc<Mutex<FullSession>>),
}

fn lock_rs(s: &Mutex<RsSession>) -> MutexGuard<'_, RsSession> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_full(s: &Mutex<FullSession>) -> MutexGuard<'_, FullSession> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

/// Key used by [`CiteRuntime::format_document_once`] (`__znSession` needs one; nothing is
/// stored under it).
const ONCE_KEY: &str = "\u{0}once";

#[derive(Default)]
struct Registry {
    entries: HashMap<String, (Backend, u64)>,
    tick: u64,
}

/// Which backend holds each open session (and the state of the Rust-side ones).
#[derive(Default)]
pub(crate) struct SessionRegistry {
    inner: Mutex<Registry>,
}

impl SessionRegistry {
    fn with<R>(&self, f: impl FnOnce(&mut Registry) -> R) -> R {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    fn insert(&self, key: String, backend: Backend) {
        self.with(|r| {
            r.tick += 1;
            let t = r.tick;
            r.entries.insert(key, (backend, t));
            // The JS side evicts its own sessions; keep this map bounded the same way.
            while r.entries.len() > DEFAULT_SESSION_CAP * 2 {
                let Some(oldest) = r
                    .entries
                    .iter()
                    .min_by_key(|(_, (_, t))| *t)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                r.entries.remove(&oldest);
            }
        });
    }

    fn touch(&self, key: &str) -> Option<Backend> {
        self.with(|r| {
            r.tick += 1;
            let t = r.tick;
            r.entries.get_mut(key).map(|(b, used)| {
                *used = t;
                b.clone()
            })
        })
    }

    fn remove(&self, key: &str) -> Option<Backend> {
        self.with(|r| r.entries.remove(key).map(|(b, _)| b))
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn clear(&self) {
        self.with(|r| r.entries.clear());
    }
}

/// Which JS host can run `__znSession`, if any.
fn js_session_call(rt: &CiteRuntime, op: &str, args: &Value) -> Option<Result<String>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let args = args.to_string();
        rt.with_citeproc(|worker| worker.session_call(op, args.clone()))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = rt;
        if !crate::cite_session_web::session_present() {
            return None;
        }
        Some(crate::cite_session_web::call(op, &args.to_string()))
    }
}

fn parse_out(raw: &str) -> Result<JsSessionOut> {
    serde_json::from_str(raw).map_err(|e| anyhow!("invalid citation session output: {e}"))
}

impl CiteRuntime {
    /// Open (or re-open) the session for a document with all of its clusters in document order,
    /// formatting the whole document once. `items` are Zotero or CSL-JSON items; `uncited` are
    /// item ids that belong in the bibliography without being cited.
    pub fn session_open(
        &self,
        key: &CiteSessionKey,
        engine: CiteRuntimeEngine,
        items: &[Value],
        clusters: &[CiteCluster],
        uncited: &[String],
        want_bibliography: bool,
    ) -> Result<CiteSessionUpdate> {
        let skey = key.as_string();
        self.sessions.remove(&skey);
        let (out, backend) = self.open_document(
            &skey,
            key,
            engine,
            items,
            clusters,
            uncited,
            want_bibliography,
            "open",
        )?;
        self.sessions.insert(skey, backend);
        Ok(out)
    }

    /// Format a whole document once, as [`Self::session_open`] does, without keeping a session
    /// (`key.doc_id` is ignored). Open sessions are left alone: nothing is evicted.
    pub fn format_document_once(
        &self,
        key: &CiteSessionKey,
        engine: CiteRuntimeEngine,
        items: &[Value],
        clusters: &[CiteCluster],
        uncited: &[String],
        want_bibliography: bool,
    ) -> Result<CiteSessionUpdate> {
        self.open_document(
            ONCE_KEY,
            key,
            engine,
            items,
            clusters,
            uncited,
            want_bibliography,
            "once",
        )
        .map(|(out, _)| out)
    }

    /// Format every cluster of a document: on the JS engine with session operation `op`
    /// (`open` keeps the session there, `once` does not), else as a Rust-side session.
    #[allow(clippy::too_many_arguments)]
    fn open_document(
        &self,
        skey: &str,
        key: &CiteSessionKey,
        mut engine: CiteRuntimeEngine,
        items: &[Value],
        clusters: &[CiteCluster],
        uncited: &[String],
        want_bibliography: bool,
        op: &str,
    ) -> Result<(CiteSessionUpdate, Backend)> {
        if engine == CiteRuntimeEngine::CiteprocJs {
            let (style_xml, locale) =
                self.styles.resolve_style_and_locale(&key.style_id, key.locale.as_deref())?;
            let csl: Vec<Value> = self.library_items_to_csl(items);
            let args = json!({
                "key": skey,
                "styleXml": style_xml,
                "localeXml": self.styles.locale_xml(&locale).as_ref(),
                "format": key.format.as_str(),
                "items": csl,
                "clusters": clusters,
                "uncited": uncited,
                "cap": DEFAULT_SESSION_CAP,
                "wantBibliography": want_bibliography,
            });
            if let Some(res) = js_session_call(self, op, &args) {
                match res.and_then(|raw| parse_out(&raw)) {
                    Ok(out) => {
                        return Ok((out.into_update(CiteRuntimeEngine::CiteprocJs), Backend::Js));
                    }
                    // A page script from before `once` existed answers "unknown session
                    // operation" (ZN_SESSION_BAD): format in Rust instead.
                    Err(err)
                        if session_error_kind(&err) == Some(CiteSessionErrorKind::Bad)
                            && !format!("{err:#}").contains("unknown session operation") =>
                    {
                        return Err(err);
                    }
                    Err(err) if citeproc_failure_falls_back(&err) => {
                        // The engine failed (not the style): asking it again for every edit
                        // would fail the same way, so this document uses Hayagriva until it is
                        // re-opened.
                        log::warn!(
                            "citeproc-js could not format the document ({err:#}); using Hayagriva for it instead"
                        );
                        engine = CiteRuntimeEngine::Hayagriva;
                    }
                    Err(err) => {
                        log::warn!(
                            "citeproc-js document session failed ({err:#}); formatting whole documents instead"
                        );
                    }
                }
            } else {
                // citeproc-js is not bundled/available; use pure-Rust citeproc-rs so document
                // sessions keep full CSL parity (locators, affixes, suppress-author, note/ibid).
                engine = CiteRuntimeEngine::CiteprocRs;
            }
        }
        // Persistent citeproc-rs session (one-shot `once` calls skip allocating a kept session and
        // run the full document pass below instead).
        if engine == CiteRuntimeEngine::CiteprocRs && op == "open" {
            let mut seen = HashSet::new();
            for c in clusters {
                if !seen.insert(c.id.clone()) {
                    return Err(anyhow!("ZN_SESSION_BAD: duplicate citation id {}", c.id));
                }
            }
            let (style_xml, lang) =
                self.styles.resolve_style_and_locale(&key.style_id, key.locale.as_deref())?;
            let items_map = items_to_citeproc_rs_map(items, self.include_paper_urls());
            let known_item_ids: HashSet<String> = items_map.keys().cloned().collect();
            let req = self.build_citeproc_rs_doc_request(
                &style_xml,
                &lang,
                items_map,
                clusters,
                uncited,
                want_bibliography,
                true,
            );
            match guard_citeproc_rs(|| citeproc::ZincDocSession::open(req))
                .and_then(|r| r.map_err(|e| anyhow!("citeproc-rs session open failed: {e}")))
            {
                Ok((session, resp)) => {
                    let mut texts = HashMap::with_capacity(clusters.len());
                    let mut citations = Vec::with_capacity(clusters.len());
                    let mut changes = Vec::with_capacity(clusters.len());
                    for (index, c) in clusters.iter().enumerate() {
                        let text = resp
                            .citations
                            .get(&c.id)
                            .map(|raw| format_citeproc_rs_html(raw, key.format))
                            .unwrap_or_default();
                        changes.push(ClusterChange {
                            index,
                            id: c.id.clone(),
                            text: text.clone(),
                        });
                        citations.push(text.clone());
                        texts.insert(c.id.clone(), text);
                    }
                    let (bibliography, bibliography_detail) = if want_bibliography {
                        format_citeproc_rs_bibliography(resp.bibliography.as_ref(), key.format)
                    } else {
                        (String::new(), None)
                    };
                    let rs = RsSession {
                        session,
                        items: items.to_vec(),
                        known_item_ids,
                        clusters: clusters.to_vec(),
                        uncited: uncited.to_vec(),
                        format: key.format,
                        texts,
                        bibliography: bibliography.clone(),
                        bibliography_detail: bibliography_detail.clone(),
                        bibliography_dirty: !want_bibliography,
                        failed: false,
                    };
                    let out = CiteSessionUpdate {
                        engine_used: CiteRuntimeEngine::CiteprocRs,
                        changes,
                        removed: Vec::new(),
                        citations: Some(citations),
                        bibliography: want_bibliography.then_some(bibliography),
                        bibliography_detail: if want_bibliography {
                            bibliography_detail
                        } else {
                            None
                        },
                        rebuilt: false,
                        citation_count: clusters.len(),
                    };
                    return Ok((out, Backend::Rs(Arc::new(Mutex::new(rs)))));
                }
                Err(err) => {
                    log::warn!(
                        "citeproc-rs persistent session open failed ({err:#}); falling back to full document pass"
                    );
                }
            }
        }
        // Rust-side session: full formats, diffed.
        let mut s = FullSession {
            engine,
            items: items.to_vec(),
            clusters: Vec::new(),
            uncited: uncited.to_vec(),
            texts: HashMap::new(),
            bibliography: String::new(),
            bibliography_detail: None,
        };
        let mut seen = HashSet::new();
        for c in clusters {
            if !seen.insert(c.id.clone()) {
                return Err(anyhow!("ZN_SESSION_BAD: duplicate citation id {}", c.id));
            }
        }
        s.clusters = clusters.to_vec();
        let mut out = self.full_session_pass(key, &mut s, Vec::new(), want_bibliography)?;
        out.citations = Some(
            s.clusters
                .iter()
                .map(|c| s.texts.get(&c.id).cloned().unwrap_or_default())
                .collect(),
        );
        Ok((out, Backend::Full(Arc::new(Mutex::new(s)))))
    }

    /// Insert, edit or move one cluster. `pre` / `post` are the clusters before and after it
    /// in the document (every one of them must already be in the session); clusters in the
    /// session that appear in neither are deleted. `items` carries data for items the cluster
    /// cites (new ones are added; changed ones re-format every cluster citing them).
    pub fn session_update_citation(
        &self,
        key: &CiteSessionKey,
        cluster: &CiteCluster,
        pre: &[ClusterRef],
        post: &[ClusterRef],
        items: &[Value],
        want_bibliography: bool,
    ) -> Result<CiteSessionUpdate> {
        let skey = key.as_string();
        loop {
            match self.sessions.touch(&skey).ok_or_else(missing)? {
                Backend::Js => {
                    let csl: Vec<Value> = self.library_items_to_csl(items);
                    let args = json!({
                        "key": skey,
                        "cluster": cluster,
                        "pre": pre,
                        "post": post,
                        "items": csl,
                        "wantBibliography": want_bibliography,
                    });
                    return self.js_op(&skey, "update", &args);
                }
                Backend::Rs(shared) => {
                    let mut guard = lock_rs(&shared);
                    if guard.failed {
                        drop(guard);
                        continue;
                    }
                    let (next_clusters, removed) =
                        match resolve_update_clusters(&guard.clusters, cluster, pre, post) {
                            Ok(v) => v,
                            Err(err) => {
                                if session_error_kind(&err) == Some(CiteSessionErrorKind::Stale) {
                                    self.sessions.remove(&skey);
                                }
                                return Err(err);
                            }
                        };
                    // A citation moved (cut and paste): citeproc-rs's kept engine does not
                    // renumber after an existing cluster changes place (found by
                    // rs_session_equivalence, Vancouver "move cluster"), so the session is
                    // reopened in the new order. Rare in practice; every other edit stays
                    // incremental.
                    if citations_moved(&guard.clusters, &next_clusters) {
                        let mut next_items = guard.items.clone();
                        merge_items(&mut next_items, items);
                        let next_uncited = guard.uncited.clone();
                        return self.reopen_rs(
                            &skey,
                            key,
                            &mut guard,
                            next_items,
                            next_clusters,
                            next_uncited,
                            removed,
                            want_bibliography,
                        );
                    }
                    let citation_input = cluster_to_citeproc_rs_input(cluster, cluster.id.clone());
                    let order = cluster_order(&next_clusters);
                    let new_items_map = items_to_citeproc_rs_map(items, self.include_paper_urls());
                    let new_item_ids: Vec<String> = new_items_map.keys().cloned().collect();
                    let res = guard_citeproc_rs(|| {
                        guard.session.update_citation(
                            citation_input,
                            &order,
                            new_items_map,
                            want_bibliography,
                        )
                    })
                    .and_then(|r| {
                        r.map_err(|e| anyhow!("citeproc-rs update_citation failed: {e}"))
                    });
                    return match res {
                        Ok(upd) => {
                            guard.known_item_ids.extend(new_item_ids);
                            merge_items(&mut guard.items, items);
                            guard.clusters = next_clusters;
                            Ok(apply_rs_update(&mut guard, upd, removed, want_bibliography))
                        }
                        Err(err) => {
                            let mut next_items = guard.items.clone();
                            merge_items(&mut next_items, items);
                            let next_uncited = guard.uncited.clone();
                            self.fallback_rs_to_full(
                                &skey,
                                key,
                                &mut guard,
                                next_items,
                                next_clusters,
                                next_uncited,
                                removed,
                                want_bibliography,
                                "update_citation",
                                &err,
                            )
                        }
                    };
                }
                Backend::Full(shared) => {
                    let mut guard = lock_full(&shared);
                    let mut s = guard.clone();
                    let (order, removed) =
                        match resolve_update_clusters(&s.clusters, cluster, pre, post) {
                            Ok(v) => v,
                            Err(err) => {
                                if session_error_kind(&err) == Some(CiteSessionErrorKind::Stale) {
                                    self.sessions.remove(&skey);
                                }
                                return Err(err);
                            }
                        };
                    s.clusters = order;
                    merge_items(&mut s.items, items);
                    let out = self.full_session_pass(key, &mut s, removed, want_bibliography)?;
                    *guard = s;
                    return Ok(out);
                }
            }
        }
    }

    /// Delete clusters. `order` is the full list of remaining clusters with their (possibly
    /// renumbered) note indexes; `None` keeps the session's order minus `ids`.
    pub fn session_remove_citations(
        &self,
        key: &CiteSessionKey,
        ids: &[String],
        order: Option<&[ClusterRef]>,
        want_bibliography: bool,
    ) -> Result<CiteSessionUpdate> {
        let skey = key.as_string();
        loop {
            match self.sessions.touch(&skey).ok_or_else(missing)? {
                Backend::Js => {
                    let args = json!({
                        "key": skey,
                        "ids": ids,
                        "order": order,
                        "wantBibliography": want_bibliography,
                    });
                    return self.js_op(&skey, "remove", &args);
                }
                Backend::Rs(shared) => {
                    let mut guard = lock_rs(&shared);
                    if guard.failed {
                        drop(guard);
                        continue;
                    }
                    let (next_clusters, removed) =
                        match resolve_remove_clusters(&guard.clusters, ids, order) {
                            Ok(v) => v,
                            Err(err) => {
                                if session_error_kind(&err) == Some(CiteSessionErrorKind::Stale) {
                                    self.sessions.remove(&skey);
                                }
                                return Err(err);
                            }
                        };
                    let rs_order = cluster_order(&next_clusters);
                    let res = guard_citeproc_rs(|| {
                        guard
                            .session
                            .remove_citations(&removed, &rs_order, want_bibliography)
                    })
                    .and_then(|r| {
                        r.map_err(|e| anyhow!("citeproc-rs remove_citations failed: {e}"))
                    });
                    return match res {
                        Ok(upd) => {
                            guard.clusters = next_clusters;
                            Ok(apply_rs_update(&mut guard, upd, removed, want_bibliography))
                        }
                        Err(err) => {
                            let next_items = guard.items.clone();
                            let next_uncited = guard.uncited.clone();
                            self.fallback_rs_to_full(
                                &skey,
                                key,
                                &mut guard,
                                next_items,
                                next_clusters,
                                next_uncited,
                                removed,
                                want_bibliography,
                                "remove_citations",
                                &err,
                            )
                        }
                    };
                }
                Backend::Full(shared) => {
                    let mut guard = lock_full(&shared);
                    let mut s = guard.clone();
                    let (next, removed) = match resolve_remove_clusters(&s.clusters, ids, order) {
                        Ok(v) => v,
                        Err(err) => {
                            if session_error_kind(&err) == Some(CiteSessionErrorKind::Stale) {
                                self.sessions.remove(&skey);
                            }
                            return Err(err);
                        }
                    };
                    s.clusters = next;
                    let out = self.full_session_pass(key, &mut s, removed, want_bibliography)?;
                    *guard = s;
                    return Ok(out);
                }
            }
        }
    }

    /// New data for some items (edited in the library). Clusters citing them are re-formatted.
    pub fn session_update_items(
        &self,
        key: &CiteSessionKey,
        items: &[Value],
        want_bibliography: bool,
    ) -> Result<CiteSessionUpdate> {
        let skey = key.as_string();
        loop {
            match self.sessions.touch(&skey).ok_or_else(missing)? {
                Backend::Js => {
                    let csl: Vec<Value> = self.library_items_to_csl(items);
                    let args = json!({
                        "key": skey,
                        "items": csl,
                        "wantBibliography": want_bibliography,
                    });
                    return self.js_op(&skey, "updateItems", &args);
                }
                Backend::Rs(shared) => {
                    let mut guard = lock_rs(&shared);
                    if guard.failed {
                        drop(guard);
                        continue;
                    }
                    let new_items_map = items_to_citeproc_rs_map(items, self.include_paper_urls());
                    let new_item_ids: Vec<String> = new_items_map.keys().cloned().collect();
                    let res = guard_citeproc_rs(|| {
                        guard.session.update_items(new_items_map, want_bibliography)
                    })
                    .and_then(|r| {
                        r.map_err(|e| anyhow!("citeproc-rs update_items failed: {e}"))
                    });
                    return match res {
                        Ok(upd) => {
                            guard.known_item_ids.extend(new_item_ids);
                            merge_items(&mut guard.items, items);
                            Ok(apply_rs_update(
                                &mut guard,
                                upd,
                                Vec::new(),
                                want_bibliography,
                            ))
                        }
                        Err(err) => {
                            let mut next_items = guard.items.clone();
                            merge_items(&mut next_items, items);
                            let next_clusters = guard.clusters.clone();
                            let next_uncited = guard.uncited.clone();
                            self.fallback_rs_to_full(
                                &skey,
                                key,
                                &mut guard,
                                next_items,
                                next_clusters,
                                next_uncited,
                                Vec::new(),
                                want_bibliography,
                                "update_items",
                                &err,
                            )
                        }
                    };
                }
                Backend::Full(shared) => {
                    let mut guard = lock_full(&shared);
                    let mut s = guard.clone();
                    merge_items(&mut s.items, items);
                    let out = self.full_session_pass(key, &mut s, Vec::new(), want_bibliography)?;
                    *guard = s;
                    return Ok(out);
                }
            }
        }
    }

    /// Replace the list of item ids shown in the bibliography without being cited.
    pub fn session_set_uncited(
        &self,
        key: &CiteSessionKey,
        uncited: &[String],
        want_bibliography: bool,
    ) -> Result<CiteSessionUpdate> {
        let skey = key.as_string();
        loop {
            match self.sessions.touch(&skey).ok_or_else(missing)? {
                Backend::Js => {
                    let args = json!({
                        "key": skey,
                        "uncited": uncited,
                        "wantBibliography": want_bibliography,
                    });
                    return self.js_op(&skey, "setUncited", &args);
                }
                Backend::Rs(shared) => {
                    let mut guard = lock_rs(&shared);
                    if guard.failed {
                        drop(guard);
                        continue;
                    }
                    let filtered: Vec<String> = uncited
                        .iter()
                        .filter(|id| guard.known_item_ids.contains(id.as_str()))
                        .cloned()
                        .collect();
                    let res = guard_citeproc_rs(|| {
                        guard.session.set_uncited(filtered, want_bibliography)
                    })
                    .and_then(|r| r.map_err(|e| anyhow!("citeproc-rs set_uncited failed: {e}")));
                    return match res {
                        Ok(upd) => {
                            guard.uncited = uncited.to_vec();
                            Ok(apply_rs_update(
                                &mut guard,
                                upd,
                                Vec::new(),
                                want_bibliography,
                            ))
                        }
                        Err(err) => {
                            let next_items = guard.items.clone();
                            let next_clusters = guard.clusters.clone();
                            self.fallback_rs_to_full(
                                &skey,
                                key,
                                &mut guard,
                                next_items,
                                next_clusters,
                                uncited.to_vec(),
                                Vec::new(),
                                want_bibliography,
                                "set_uncited",
                                &err,
                            )
                        }
                    };
                }
                Backend::Full(shared) => {
                    let mut guard = lock_full(&shared);
                    let mut s = guard.clone();
                    s.uncited = uncited.to_vec();
                    let out = self.full_session_pass(key, &mut s, Vec::new(), want_bibliography)?;
                    *guard = s;
                    return Ok(out);
                }
            }
        }
    }

    /// The document's bibliography as the session currently stands.
    pub fn session_bibliography(&self, key: &CiteSessionKey) -> Result<String> {
        let skey = key.as_string();
        loop {
            match self.sessions.touch(&skey).ok_or_else(missing)? {
                Backend::Js => {
                    let out = self.js_op(&skey, "bibliography", &json!({ "key": skey }))?;
                    return Ok(out.bibliography.unwrap_or_default());
                }
                Backend::Rs(shared) => {
                    let mut guard = lock_rs(&shared);
                    if guard.failed {
                        drop(guard);
                        continue;
                    }
                    let (bib, _) = self.rs_bibliography(&skey, key, &mut guard)?;
                    return Ok(bib);
                }
                Backend::Full(s) => return Ok(lock_full(&s).bibliography.clone()),
            }
        }
    }

    /// The document's bibliography entry by entry (`None` when the engine reports no entries).
    pub fn session_bibliography_detail(&self, key: &CiteSessionKey) -> Result<Option<BibliographyDetail>> {
        let skey = key.as_string();
        loop {
            match self.sessions.touch(&skey).ok_or_else(missing)? {
                Backend::Js => {
                    return Ok(self
                        .js_op(&skey, "bibliography", &json!({ "key": skey }))?
                        .bibliography_detail);
                }
                Backend::Rs(shared) => {
                    let mut guard = lock_rs(&shared);
                    if guard.failed {
                        drop(guard);
                        continue;
                    }
                    let (_, detail) = self.rs_bibliography(&skey, key, &mut guard)?;
                    return Ok(detail);
                }
                Backend::Full(s) => return Ok(lock_full(&s).bibliography_detail.clone()),
            }
        }
    }

    /// Every cluster's current `(id, text)` in document order.
    pub fn session_citations(&self, key: &CiteSessionKey) -> Result<Vec<(String, String)>> {
        let skey = key.as_string();
        loop {
            match self.sessions.touch(&skey).ok_or_else(missing)? {
                Backend::Js => {
                    #[derive(Deserialize)]
                    struct Out {
                        ids: Vec<String>,
                        citations: Vec<String>,
                    }
                    let raw = js_session_call(self, "citations", &json!({ "key": skey }))
                        .ok_or_else(missing)?
                        .map_err(|e| self.session_failed(&skey, e))?;
                    let out: Out = serde_json::from_str(&raw)?;
                    return Ok(out.ids.into_iter().zip(out.citations).collect());
                }
                Backend::Rs(shared) => {
                    let s = lock_rs(&shared);
                    if s.failed {
                        drop(s);
                        continue;
                    }
                    return Ok(s
                        .clusters
                        .iter()
                        .map(|c| {
                            (
                                c.id.clone(),
                                s.texts.get(&c.id).cloned().unwrap_or_default(),
                            )
                        })
                        .collect());
                }
                Backend::Full(s) => {
                    let s = lock_full(&s);
                    return Ok(s
                        .clusters
                        .iter()
                        .map(|c| {
                            (
                                c.id.clone(),
                                s.texts.get(&c.id).cloned().unwrap_or_default(),
                            )
                        })
                        .collect());
                }
            }
        }
    }

    /// Close a document's session. Returns `true` when one was open.
    pub fn session_close(&self, key: &CiteSessionKey) -> bool {
        let skey = key.as_string();
        match self.sessions.remove(&skey) {
            Some(Backend::Js) => {
                // Only a running engine holds the session (a restarted one starts empty).
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(worker) = self.live_citeproc_worker() {
                    let _ = worker.session_call("close", json!({ "key": skey }).to_string());
                }
                #[cfg(target_arch = "wasm32")]
                let _ = js_session_call(self, "close", &json!({ "key": skey }));
                true
            }
            Some(Backend::Rs(_)) | Some(Backend::Full(_)) => true,
            None => false,
        }
    }

    /// Return the current bibliography string and detail for an [`RsSession`], fetching it lazily
    /// from `ZincDocSession::bibliography` when earlier edits skipped bibliography formatting.
    fn rs_bibliography(
        &self,
        skey: &str,
        key: &CiteSessionKey,
        guard: &mut RsSession,
    ) -> Result<(String, Option<BibliographyDetail>)> {
        if !guard.bibliography_dirty {
            return Ok((
                guard.bibliography.clone(),
                guard.bibliography_detail.clone(),
            ));
        }
        match guard_citeproc_rs(|| guard.session.bibliography()) {
            Ok(bib_opt) => {
                let (bib, detail) =
                    format_citeproc_rs_bibliography(bib_opt.as_ref(), guard.format);
                guard.bibliography = bib.clone();
                guard.bibliography_detail = detail.clone();
                guard.bibliography_dirty = false;
                Ok((bib, detail))
            }
            Err(err) => {
                let next_items = guard.items.clone();
                let next_clusters = guard.clusters.clone();
                let next_uncited = guard.uncited.clone();
                let out = self.fallback_rs_to_full(
                    skey,
                    key,
                    guard,
                    next_items,
                    next_clusters,
                    next_uncited,
                    Vec::new(),
                    true,
                    "bibliography",
                    &err,
                )?;
                Ok((out.bibliography.unwrap_or_default(), out.bibliography_detail))
            }
        }
    }

    /// Drop a failing persistent `citeproc-rs` session and complete the request with a full
    /// document pass (`Backend::Full`, `rebuilt: true`) so a fork error or panic never loses a
    /// document.
    #[allow(clippy::too_many_arguments)]
    /// Reopen a citeproc-rs document in its new state (a fresh kept engine) and report only the
    /// citations whose text differs from before, as an incremental edit would.
    #[allow(clippy::too_many_arguments)]
    fn reopen_rs(
        &self,
        skey: &str,
        key: &CiteSessionKey,
        guard: &mut RsSession,
        items: Vec<Value>,
        clusters: Vec<CiteCluster>,
        uncited: Vec<String>,
        removed: Vec<String>,
        want_bibliography: bool,
    ) -> Result<CiteSessionUpdate> {
        let before = guard.texts.clone();
        guard.failed = true;
        self.sessions.remove(skey);
        let (mut upd, backend) = self.open_document(
            skey,
            key,
            CiteRuntimeEngine::CiteprocRs,
            &items,
            &clusters,
            &uncited,
            want_bibliography,
            // "open" so the document gets a kept (persistent) engine again
            "open",
        )?;
        upd.changes.retain(|c| before.get(&c.id) != Some(&c.text));
        upd.removed = removed;
        upd.citations = None;
        upd.rebuilt = true;
        self.sessions.insert(skey.to_owned(), backend);
        Ok(upd)
    }

    fn fallback_rs_to_full(
        &self,
        skey: &str,
        key: &CiteSessionKey,
        guard: &mut RsSession,
        items: Vec<Value>,
        clusters: Vec<CiteCluster>,
        uncited: Vec<String>,
        removed: Vec<String>,
        want_bibliography: bool,
        op: &str,
        err: &anyhow::Error,
    ) -> Result<CiteSessionUpdate> {
        log::warn!(
            "citeproc-rs persistent session {op} failed ({err:#}); dropping persistent session and falling back to full document pass"
        );
        guard.failed = true;
        self.sessions.remove(skey);
        let mut full = FullSession {
            engine: CiteRuntimeEngine::CiteprocRs,
            items,
            clusters,
            uncited,
            texts: guard.texts.clone(),
            bibliography: guard.bibliography.clone(),
            bibliography_detail: guard.bibliography_detail.clone(),
        };
        let out = self.full_session_pass(key, &mut full, removed, want_bibliography)?;
        self.sessions
            .insert(skey.to_owned(), Backend::Full(Arc::new(Mutex::new(full))));
        Ok(out)
    }

    fn js_op(&self, skey: &str, op: &str, args: &Value) -> Result<CiteSessionUpdate> {
        let raw = js_session_call(self, op, args)
            .ok_or_else(missing)?
            .map_err(|e| self.session_failed(skey, e))?;
        Ok(parse_out(&raw)?.into_update(CiteRuntimeEngine::CiteprocJs))
    }

    /// The JS side drops a session on any failure except a malformed request. When the engine
    /// itself failed (worker restarted, request stopped by the time limit, ...), the session is
    /// gone too: report it missing so the caller re-opens the document, which falls back to
    /// Hayagriva if the engine keeps failing.
    fn session_failed(&self, skey: &str, err: anyhow::Error) -> anyhow::Error {
        if session_error_kind(&err) != Some(CiteSessionErrorKind::Bad) {
            self.sessions.remove(skey);
        }
        if session_error_kind(&err).is_none() && citeproc_failure_falls_back(&err) {
            return anyhow!("ZN_SESSION_MISSING: the citation engine was restarted ({err:#})");
        }
        err
    }

    fn full_session_pass(
        &self,
        key: &CiteSessionKey,
        s: &mut FullSession,
        removed: Vec<String>,
        want_bibliography: bool,
    ) -> Result<CiteSessionUpdate> {
        let id_lists: Vec<Vec<String>> = s
            .clusters
            .iter()
            .map(|c| c.items.iter().map(|i| i.id.clone()).collect())
            .collect();
        let (texts, bibliography, detail, engine_used) = if s.engine == CiteRuntimeEngine::CiteprocRs
        {
            // Keep locators, prefixes, suffixes, suppress-author, note numbers and uncited items
            // (a bare id list would drop them).
            let (style_xml, lang) =
                self.styles.resolve_style_and_locale(&key.style_id, key.locale.as_deref())?;
            let csl: Vec<Value> = self.library_items_to_csl(&s.items);
            let (t, b, d) = self.format_document_citeproc_rs(
                &style_xml,
                &lang,
                csl,
                &s.clusters,
                &s.uncited,
                key.format,
            )?;
            (t, b, d, CiteRuntimeEngine::CiteprocRs)
        } else if s.engine == CiteRuntimeEngine::Hayagriva {
            // Preserve locators, affixes, suppress-author, note numbers and uncited items in
            // Hayagriva document sessions as well.
            let (style_xml, lang) =
                self.styles.resolve_style_and_locale(&key.style_id, key.locale.as_deref())?;
            let csl: Vec<Value> = self.library_items_to_csl(&s.items);
            let (t, b) = self.format_document_clusters_hayagriva(
                &style_xml,
                &lang,
                csl,
                &s.clusters,
                &s.uncited,
                key.format,
            )?;
            (t, b, None, CiteRuntimeEngine::Hayagriva)
        } else {
            let (t, b, e) = self.format_document_with_engine(
                s.engine,
                &key.style_id,
                &s.items,
                &id_lists,
                key.format,
            )?;
            (t, b, None, e)
        };
        let mut changes = Vec::new();
        let mut next = HashMap::with_capacity(texts.len());
        for (index, (c, text)) in s.clusters.iter().zip(texts).enumerate() {
            if s.texts.get(&c.id) != Some(&text) {
                changes.push(ClusterChange {
                    index,
                    id: c.id.clone(),
                    text: text.clone(),
                });
            }
            next.insert(c.id.clone(), text);
        }
        s.texts = next;
        s.bibliography = bibliography;
        s.bibliography_detail = detail;
        Ok(CiteSessionUpdate {
            engine_used,
            changes,
            removed,
            citations: None,
            bibliography: want_bibliography.then(|| s.bibliography.clone()),
            bibliography_detail: if want_bibliography {
                s.bibliography_detail.clone()
            } else {
                None
            },
            rebuilt: true,
            citation_count: s.clusters.len(),
        })
    }
}

fn cluster_order(clusters: &[CiteCluster]) -> Vec<(String, u32)> {
    clusters
        .iter()
        .map(|c| (c.id.clone(), c.note_index.unwrap_or(0)))
        .collect()
}

fn cluster_has_known_item(c: &CiteCluster, known_item_ids: &HashSet<String>) -> bool {
    c.items
        .iter()
        .any(|item| !item.id.is_empty() && known_item_ids.contains(&item.id))
}

/// Apply an incremental [`citeproc::ZincDocUpdate`] to `s`, returning only the clusters whose
/// rendered text changed (each with its position in `s.clusters` after the update).
fn apply_rs_update(
    s: &mut RsSession,
    upd: citeproc::ZincDocUpdate,
    removed: Vec<String>,
    want_bibliography: bool,
) -> CiteSessionUpdate {
    let prev_texts = std::mem::take(&mut s.texts);
    let mut next_texts = HashMap::with_capacity(s.clusters.len());
    let mut changes = Vec::new();
    for (index, c) in s.clusters.iter().enumerate() {
        let text = if let Some(raw_html) = upd.citations.get(&c.id) {
            format_citeproc_rs_html(raw_html, s.format)
        } else if cluster_has_known_item(c, &s.known_item_ids) {
            prev_texts.get(&c.id).cloned().unwrap_or_default()
        } else {
            String::new()
        };
        if prev_texts.get(&c.id) != Some(&text) {
            changes.push(ClusterChange {
                index,
                id: c.id.clone(),
                text: text.clone(),
            });
        }
        next_texts.insert(c.id.clone(), text);
    }
    s.texts = next_texts;
    let (bibliography, bibliography_detail) = if want_bibliography {
        let (bib, detail) = format_citeproc_rs_bibliography(upd.bibliography.as_ref(), s.format);
        s.bibliography = bib.clone();
        s.bibliography_detail = detail.clone();
        s.bibliography_dirty = false;
        (Some(bib), detail)
    } else {
        s.bibliography_dirty = true;
        (None, None)
    };
    CiteSessionUpdate {
        engine_used: CiteRuntimeEngine::CiteprocRs,
        changes,
        removed,
        citations: None,
        bibliography,
        bibliography_detail,
        rebuilt: false,
        citation_count: s.clusters.len(),
    }
}

/// Whether the citations present both before and after an edit are in a different order (a
/// citation was moved), as opposed to one inserted, edited in place or removed.
fn citations_moved(before: &[CiteCluster], after: &[CiteCluster]) -> bool {
    let in_after: HashSet<&str> = after.iter().map(|c| c.id.as_str()).collect();
    let in_before: HashSet<&str> = before.iter().map(|c| c.id.as_str()).collect();
    let old: Vec<&str> = before.iter().map(|c| c.id.as_str()).filter(|id| in_after.contains(id)).collect();
    let new: Vec<&str> = after.iter().map(|c| c.id.as_str()).filter(|id| in_before.contains(id)).collect();
    old != new
}

/// Validate `pre` / `post` against `current` and build the post-update cluster order plus the ids
/// dropped because they appeared in neither `pre`, `cluster`, nor `post`.
fn resolve_update_clusters(
    current: &[CiteCluster],
    cluster: &CiteCluster,
    pre: &[ClusterRef],
    post: &[ClusterRef],
) -> Result<(Vec<CiteCluster>, Vec<String>)> {
    let by_id: HashMap<&str, &CiteCluster> =
        current.iter().map(|c| (c.id.as_str(), c)).collect();
    for (id, _) in pre.iter().chain(post) {
        if !by_id.contains_key(id.as_str()) {
            return Err(anyhow!("ZN_SESSION_STALE: unknown citation {id}"));
        }
    }
    let mut seen = HashSet::with_capacity(pre.len() + 1 + post.len());
    for id in pre
        .iter()
        .map(|(id, _)| id.as_str())
        .chain(std::iter::once(cluster.id.as_str()))
        .chain(post.iter().map(|(id, _)| id.as_str()))
    {
        if !seen.insert(id) {
            return Err(anyhow!("ZN_SESSION_BAD: a citation appears twice"));
        }
    }
    let from_ctx = |list: &[ClusterRef]| -> Vec<CiteCluster> {
        list.iter()
            .filter_map(|(id, ni)| {
                let mut c = (*by_id.get(id.as_str())?).clone();
                if *ni > 0 {
                    c.note_index = Some(*ni);
                }
                Some(c)
            })
            .collect()
    };
    let mut next = from_ctx(pre);
    next.push(cluster.clone());
    next.extend(from_ctx(post));
    let removed: Vec<String> = current
        .iter()
        .filter(|c| !seen.contains(c.id.as_str()))
        .map(|c| c.id.clone())
        .collect();
    Ok((next, removed))
}

/// Build the post-removal cluster order plus the removed citation ids.
fn resolve_remove_clusters(
    current: &[CiteCluster],
    ids: &[String],
    order: Option<&[ClusterRef]>,
) -> Result<(Vec<CiteCluster>, Vec<String>)> {
    match order {
        Some(order) => {
            let by_id: HashMap<&str, &CiteCluster> =
                current.iter().map(|c| (c.id.as_str(), c)).collect();
            let mut seen = HashSet::with_capacity(order.len());
            let mut next = Vec::with_capacity(order.len());
            for (id, ni) in order {
                let Some(existing) = by_id.get(id.as_str()) else {
                    return Err(anyhow!("ZN_SESSION_STALE: unknown citation {id}"));
                };
                if !seen.insert(id.as_str()) {
                    return Err(anyhow!("ZN_SESSION_BAD: a citation appears twice"));
                }
                let mut c = (*existing).clone();
                if *ni > 0 {
                    c.note_index = Some(*ni);
                }
                next.push(c);
            }
            let removed: Vec<String> = current
                .iter()
                .filter(|c| !seen.contains(c.id.as_str()))
                .map(|c| c.id.clone())
                .collect();
            Ok((next, removed))
        }
        None => {
            let gone: HashSet<&str> = ids.iter().map(String::as_str).collect();
            let mut next = Vec::with_capacity(current.len());
            let mut removed = Vec::new();
            for c in current {
                if gone.contains(c.id.as_str()) {
                    removed.push(c.id.clone());
                } else {
                    next.push(c.clone());
                }
            }
            Ok((next, removed))
        }
    }
}

fn item_id(v: &Value) -> Option<String> {
    let obj = v.as_object()?;
    ["id", "key"]
        .iter()
        .find_map(|k| {
            obj.get(*k).and_then(|x| {
                x.as_str()
                    .map(str::to_owned)
                    .or_else(|| x.as_i64().map(|n| n.to_string()))
            })
        })
        .or_else(|| obj.get("data").and_then(item_id))
}

fn merge_items(items: &mut Vec<Value>, new: &[Value]) {
    for n in new {
        let id = item_id(n);
        match id.and_then(|id| {
            items
                .iter()
                .position(|v| item_id(v).as_deref() == Some(id.as_str()))
        }) {
            Some(pos) => items[pos] = n.clone(),
            None => items.push(n.clone()),
        }
    }
}

fn api_str_field<'a>(body: &'a Value, name: &str) -> Option<&'a str> {
    body.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn api_session_key(body: &Value, doc_id: &str) -> CiteSessionKey {
    let format = match api_str_field(body, "format")
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("text") => CiteOutputFormat::Text,
        _ => CiteOutputFormat::Html,
    };
    CiteSessionKey::new(
        doc_id,
        api_str_field(body, "style").unwrap_or("apa"),
        api_str_field(body, "locale"),
        format,
    )
}

fn api_engine(rt: &CiteRuntime, body: &Value) -> CiteRuntimeEngine {
    match api_str_field(body, "engine")
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("hayagriva") => CiteRuntimeEngine::Hayagriva,
        Some("citeproc-rs") | Some("citeproc_rs") => CiteRuntimeEngine::CiteprocRs,
        Some("citeproc-js") | Some("citeproc_js") | Some("citeproc") => {
            CiteRuntimeEngine::CiteprocJs
        }
        _ => rt.document_engine(),
    }
}

fn api_parse_cluster(v: &Value, idx: usize) -> std::result::Result<CiteCluster, String> {
    match v {
        Value::Array(ids) => {
            let ids: Vec<String> = ids
                .iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect();
            Ok(CiteCluster::from_ids(format!("c{idx}"), &ids))
        }
        Value::Object(_) => {
            let mut c: CiteCluster = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid cluster {idx}: {e}"))?;
            if c.id.is_empty() {
                c.id = format!("c{idx}");
            }
            for item in &mut c.items {
                if item.locator.as_deref().is_some_and(str::is_empty) {
                    item.locator = None;
                }
                if item.label.as_deref().is_some_and(str::is_empty) {
                    item.label = None;
                }
                if item.prefix.as_deref().is_some_and(str::is_empty) {
                    item.prefix = None;
                }
                if item.suffix.as_deref().is_some_and(str::is_empty) {
                    item.suffix = None;
                }
            }
            Ok(c)
        }
        _ => Err(format!("invalid cluster {idx}")),
    }
}

fn api_parse_refs(
    v: Option<&Value>,
    name: &str,
) -> std::result::Result<Vec<ClusterRef>, String> {
    let Some(v) = v else { return Ok(Vec::new()) };
    let arr = v
        .as_array()
        .ok_or_else(|| format!("{name} must be an array"))?;
    arr.iter()
        .map(|e| match e {
            Value::Array(p) => {
                let id = p
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("invalid {name} entry"))?;
                let ni = p.get(1).and_then(Value::as_u64).unwrap_or(0) as u32;
                Ok((id.to_owned(), ni))
            }
            Value::String(id) => Ok((id.clone(), 0)),
            _ => Err(format!("invalid {name} entry")),
        })
        .collect()
}

fn api_update_json(u: &CiteSessionUpdate) -> Value {
    let mut v = serde_json::to_value(u).unwrap_or_else(|_| json!({}));
    if let Some(m) = v.as_object_mut() {
        let engine = match u.engine_used {
            CiteRuntimeEngine::CiteprocJs => "citeproc-js",
            CiteRuntimeEngine::Hayagriva => "hayagriva",
            CiteRuntimeEngine::CiteprocRs => "citeproc-rs",
        };
        m.insert("engine".to_owned(), Value::String(engine.to_owned()));
    }
    v
}

fn api_session_err(err: &anyhow::Error) -> (u16, Value) {
    match session_error_kind(err) {
        Some(CiteSessionErrorKind::Missing) => (
            409,
            json!({ "error": "no citation session for this document", "code": "session-missing" }),
        ),
        Some(CiteSessionErrorKind::Stale) => (
            409,
            json!({ "error": format!("{err:#}"), "code": "session-stale" }),
        ),
        Some(CiteSessionErrorKind::Bad) => (400, json!({ "error": format!("{err:#}") })),
        None => (422, json!({ "error": format!("{err:#}") })),
    }
}

impl CiteRuntime {
    /// Handle one JSON request in the `/api/cite/document/*` wire format (`""`, `"update"`,
    /// `"remove"`, `"items"`, `"bibliography"`, `"style"`, `"close"`), returning `(http_status,
    /// response_json)`. Used by the browser/WASM Word sidebar demo and tests without requiring an
    /// HTTP server or `citeproc-js`.
    pub fn dispatch_document_api_json(&self, action: &str, body_json: &str) -> (u16, String) {
        let (status, val) = self.dispatch_document_api_value(action, body_json);
        (
            status,
            serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_owned()),
        )
    }

    fn dispatch_document_api_value(&self, action: &str, body_json: &str) -> (u16, Value) {
        let body: Value = match serde_json::from_str(body_json) {
            Ok(Value::Object(m)) => Value::Object(m),
            Ok(_) => return (400, json!({ "error": "request body must be a JSON object" })),
            Err(e) => return (400, json!({ "error": format!("invalid JSON body: {e}") })),
        };

        let want_bib = |default: bool| {
            body.get("wantBibliography")
                .and_then(Value::as_bool)
                .unwrap_or(default)
        };
        let items_of = || -> Vec<Value> {
            body.get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };

        match action {
            "style" => {
                let id = api_str_field(&body, "style").unwrap_or("apa");
                match self.style_summary(id, api_str_field(&body, "locale")) {
                    Ok(s) => (200, serde_json::to_value(s).unwrap_or_else(|_| json!({}))),
                    Err(e) => (
                        404,
                        json!({ "error": format!("{e:#}"), "code": "unknown-style" }),
                    ),
                }
            }
            "" => {
                let clusters: std::result::Result<Vec<CiteCluster>, String> = body
                    .get("clusters")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .enumerate()
                            .map(|(i, c)| api_parse_cluster(c, i))
                            .collect()
                    })
                    .unwrap_or_else(|| Ok(Vec::new()));
                let clusters = match clusters {
                    Ok(c) => c,
                    Err(e) => return (400, json!({ "error": e })),
                };
                let uncited: Vec<String> = body
                    .get("uncited")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let items = items_of();
                let doc = api_str_field(&body, "docId");
                let key = api_session_key(&body, doc.unwrap_or(""));
                let engine = api_engine(self, &body);
                let want = want_bib(true);
                let res = match doc {
                    Some(_) => self.session_open(&key, engine, &items, &clusters, &uncited, want),
                    None => {
                        self.format_document_once(&key, engine, &items, &clusters, &uncited, want)
                    }
                };
                match res {
                    Ok(u) => {
                        let mut v = api_update_json(&u);
                        if let Some(m) = v.as_object_mut() {
                            m.insert("session".to_owned(), Value::Bool(doc.is_some()));
                        }
                        (200, v)
                    }
                    Err(e) => api_session_err(&e),
                }
            }
            "update" => {
                let Some(doc) = api_str_field(&body, "docId") else {
                    return (400, json!({ "error": "docId is required" }));
                };
                let Some(raw_cluster) = body.get("cluster") else {
                    return (400, json!({ "error": "cluster is required" }));
                };
                let cluster = match api_parse_cluster(raw_cluster, 0) {
                    Ok(c) => c,
                    Err(e) => return (400, json!({ "error": e })),
                };
                let pre = match api_parse_refs(body.get("pre"), "pre") {
                    Ok(v) => v,
                    Err(e) => return (400, json!({ "error": e })),
                };
                let post = match api_parse_refs(body.get("post"), "post") {
                    Ok(v) => v,
                    Err(e) => return (400, json!({ "error": e })),
                };
                let key = api_session_key(&body, doc);
                match self.session_update_citation(
                    &key,
                    &cluster,
                    &pre,
                    &post,
                    &items_of(),
                    want_bib(false),
                ) {
                    Ok(u) => (200, api_update_json(&u)),
                    Err(e) => api_session_err(&e),
                }
            }
            "remove" => {
                let Some(doc) = api_str_field(&body, "docId") else {
                    return (400, json!({ "error": "docId is required" }));
                };
                let ids: Vec<String> = body
                    .get("ids")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let order = match body.get("order") {
                    Some(v) if !v.is_null() => match api_parse_refs(Some(v), "order") {
                        Ok(o) => Some(o),
                        Err(e) => return (400, json!({ "error": e })),
                    },
                    _ => None,
                };
                let key = api_session_key(&body, doc);
                match self.session_remove_citations(&key, &ids, order.as_deref(), want_bib(false)) {
                    Ok(u) => (200, api_update_json(&u)),
                    Err(e) => api_session_err(&e),
                }
            }
            "items" => {
                let Some(doc) = api_str_field(&body, "docId") else {
                    return (400, json!({ "error": "docId is required" }));
                };
                let key = api_session_key(&body, doc);
                match self.session_update_items(&key, &items_of(), want_bib(false)) {
                    Ok(u) => (200, api_update_json(&u)),
                    Err(e) => api_session_err(&e),
                }
            }
            "bibliography" => {
                let Some(doc) = api_str_field(&body, "docId") else {
                    return (400, json!({ "error": "docId is required" }));
                };
                let key = api_session_key(&body, doc);
                match (
                    self.session_bibliography(&key),
                    self.session_bibliography_detail(&key),
                ) {
                    (Ok(b), Ok(d)) => (200, json!({ "bibliography": b, "bibliographyDetail": d })),
                    (Err(e), _) | (_, Err(e)) => api_session_err(&e),
                }
            }
            "close" => {
                let Some(doc) = api_str_field(&body, "docId") else {
                    return (400, json!({ "error": "docId is required" }));
                };
                let key = api_session_key(&body, doc);
                (200, json!({ "closed": self.session_close(&key) }))
            }
            _ => (404, json!({ "error": "not found" })),
        }
    }
}
