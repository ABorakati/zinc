//! Persistent per-document citation sessions: Zotero's word-processor model, where one
//! `CSL.Engine` lives as long as the document and each edit sends only the changed citation
//! cluster with the clusters before and after it (`processCitationCluster(citation, pre, post)`).
//! The engine answers with just the clusters whose text changed (renumbering, ibid./subsequent
//! forms and disambiguation included).
//!
//! Backends, chosen when a session is opened:
//! - `citeproc-js` on the desktop V8 or QuickJS worker (`cite_session_v8` / `cite_session_qjs`)
//!   or the browser page's JS engine (`cite_session_web`), all running `js/citeproc_session.js`;
//! - otherwise (Hayagriva, citeproc-js missing, or an old page script without session support) a
//!   session kept here in Rust that re-formats the whole document with
//!   [`CiteRuntime::format_document`] and returns the difference, so callers see one API.
//!
//! Sessions are keyed by [`CiteSessionKey`] (document + style + locale + output format) and
//! evicted least-recently-used beyond [`DEFAULT_SESSION_CAP`]; the QuickJS worker also drops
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
    zotero_item_to_csl_json,
};

/// Session glue shared by the QuickJS worker and the browser page (after `citeproc_helpers.js`).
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
        Ok(CiteStyleSummary {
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
        })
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

#[derive(Debug, Clone)]
enum Backend {
    /// Lives in the JS engine (QuickJS worker or browser page).
    Js,
    /// Kept here. The mutex serializes operations on one document: each holds it across its
    /// whole format pass, so concurrent edits apply one after the other instead of the later
    /// write-back dropping the earlier edit.
    Full(Arc<Mutex<FullSession>>),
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
            let (style_xml, default_locale) = self.styles.resolve_style(&key.style_id)?;
            let locale = key.locale.clone().unwrap_or(default_locale);
            let csl: Vec<Value> = items.iter().map(zotero_item_to_csl_json).collect();
            let args = json!({
                "key": skey,
                "styleXml": style_xml,
                "localeXml": self.styles.locale_xml(&locale),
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
        match self.sessions.touch(&skey).ok_or_else(missing)? {
            Backend::Js => {
                let csl: Vec<Value> = items.iter().map(zotero_item_to_csl_json).collect();
                let args = json!({
                    "key": skey,
                    "cluster": cluster,
                    "pre": pre,
                    "post": post,
                    "items": csl,
                    "wantBibliography": want_bibliography,
                });
                self.js_op(&skey, "update", &args)
            }
            Backend::Full(shared) => {
                let mut guard = lock_full(&shared);
                let mut s = guard.clone();
                let known: HashSet<&str> = s.clusters.iter().map(|c| c.id.as_str()).collect();
                for (id, _) in pre.iter().chain(post) {
                    if !known.contains(id.as_str()) {
                        self.sessions.remove(&skey);
                        return Err(anyhow!("ZN_SESSION_STALE: unknown citation {id}"));
                    }
                }
                let by_id: HashMap<String, CiteCluster> =
                    s.clusters.drain(..).map(|c| (c.id.clone(), c)).collect();
                let from_ctx = |list: &[ClusterRef]| -> Vec<CiteCluster> {
                    list.iter()
                        .filter_map(|(id, ni)| {
                            let mut c = by_id.get(id)?.clone();
                            if *ni > 0 {
                                c.note_index = Some(*ni);
                            }
                            Some(c)
                        })
                        .collect()
                };
                let mut order = from_ctx(pre);
                order.push(cluster.clone());
                order.extend(from_ctx(post));
                let keep: HashSet<&str> = order.iter().map(|c| c.id.as_str()).collect();
                let removed: Vec<String> = by_id
                    .keys()
                    .filter(|id| !keep.contains(id.as_str()))
                    .cloned()
                    .collect();
                s.clusters = order;
                merge_items(&mut s.items, items);
                let out = self.full_session_pass(key, &mut s, removed, want_bibliography)?;
                *guard = s;
                Ok(out)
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
        match self.sessions.touch(&skey).ok_or_else(missing)? {
            Backend::Js => {
                let args = json!({
                    "key": skey,
                    "ids": ids,
                    "order": order,
                    "wantBibliography": want_bibliography,
                });
                self.js_op(&skey, "remove", &args)
            }
            Backend::Full(shared) => {
                let mut guard = lock_full(&shared);
                let mut s = guard.clone();
                let gone: HashSet<&str> = ids.iter().map(String::as_str).collect();
                let old = std::mem::take(&mut s.clusters);
                let (next, removed) = match order {
                    Some(order) => {
                        let mut by_id: HashMap<String, CiteCluster> =
                            old.into_iter().map(|c| (c.id.clone(), c)).collect();
                        let mut next = Vec::with_capacity(order.len());
                        for (id, ni) in order {
                            let Some(mut c) = by_id.remove(id) else {
                                self.sessions.remove(&skey);
                                return Err(anyhow!("ZN_SESSION_STALE: unknown citation {id}"));
                            };
                            if *ni > 0 {
                                c.note_index = Some(*ni);
                            }
                            next.push(c);
                        }
                        (next, by_id.into_keys().collect())
                    }
                    None => {
                        let (gone_c, kept): (Vec<_>, Vec<_>) =
                            old.into_iter().partition(|c| gone.contains(c.id.as_str()));
                        (kept, gone_c.into_iter().map(|c| c.id).collect())
                    }
                };
                s.clusters = next;
                let out = self.full_session_pass(key, &mut s, removed, want_bibliography)?;
                *guard = s;
                Ok(out)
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
        match self.sessions.touch(&skey).ok_or_else(missing)? {
            Backend::Js => {
                let csl: Vec<Value> = items.iter().map(zotero_item_to_csl_json).collect();
                let args =
                    json!({ "key": skey, "items": csl, "wantBibliography": want_bibliography });
                self.js_op(&skey, "updateItems", &args)
            }
            Backend::Full(shared) => {
                let mut guard = lock_full(&shared);
                let mut s = guard.clone();
                merge_items(&mut s.items, items);
                let out = self.full_session_pass(key, &mut s, Vec::new(), want_bibliography)?;
                *guard = s;
                Ok(out)
            }
        }
    }

    /// The document's bibliography as the session currently stands.
    pub fn session_bibliography(&self, key: &CiteSessionKey) -> Result<String> {
        let skey = key.as_string();
        match self.sessions.touch(&skey).ok_or_else(missing)? {
            Backend::Js => {
                let out = self.js_op(&skey, "bibliography", &json!({ "key": skey }))?;
                Ok(out.bibliography.unwrap_or_default())
            }
            Backend::Full(s) => Ok(lock_full(&s).bibliography.clone()),
        }
    }

    /// The document's bibliography entry by entry (`None` when the engine reports no entries).
    pub fn session_bibliography_detail(&self, key: &CiteSessionKey) -> Result<Option<BibliographyDetail>> {
        let skey = key.as_string();
        match self.sessions.touch(&skey).ok_or_else(missing)? {
            Backend::Js => Ok(self
                .js_op(&skey, "bibliography", &json!({ "key": skey }))?
                .bibliography_detail),
            Backend::Full(s) => Ok(lock_full(&s).bibliography_detail.clone()),
        }
    }

    /// Every cluster's current `(id, text)` in document order.
    pub fn session_citations(&self, key: &CiteSessionKey) -> Result<Vec<(String, String)>> {
        let skey = key.as_string();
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
                Ok(out.ids.into_iter().zip(out.citations).collect())
            }
            Backend::Full(s) => {
                let s = lock_full(&s);
                Ok(s.clusters
                .iter()
                .map(|c| {
                    (
                        c.id.clone(),
                        s.texts.get(&c.id).cloned().unwrap_or_default(),
                    )
                })
                .collect())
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
            Some(Backend::Full(_)) => true,
            None => false,
        }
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
            let (style_xml, default_locale) = self.styles.resolve_style(&key.style_id)?;
            let lang = key.locale.clone().unwrap_or(default_locale);
            let csl: Vec<Value> = s.items.iter().map(zotero_item_to_csl_json).collect();
            let (t, b, d) = self.format_document_citeproc_rs(
                &style_xml,
                &lang,
                csl,
                &s.clusters,
                &s.uncited,
                key.format,
            )?;
            (t, b, d, CiteRuntimeEngine::CiteprocRs)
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
