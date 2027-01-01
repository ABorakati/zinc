//! Parallel, rate-limited `add_items` lookup and PDF download/storage for MCP (`/mcp` and `--mcp-stdio`).
//!
//! Runs phase 1 network lookups without holding any database connection, lock, or transaction.
//! Uses `UreqHttpBackend::public_web()` by default so untrusted addresses from an assistant cannot
//! reach this computer or the local network.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use zn_base::traits::HttpBackend;
use zn_base::util::netguard::{ParsedUrl, is_private_host};
use zn_connector::additems::api::{
    AddFileEnv, AddFileRequest, add_file_with, pdf_name_from_url,
};
use zn_connector::additems::identifiers::{IdKind, ParsedId, parse_identifiers};
use zn_connector::additems::sources::{
    fetch_arxiv_batch, fetch_by_identifier, fetch_pubmed_batch, fetch_url_metadata,
};
use zn_connector::references::sources::{NetOptions, mailto_for};
use zn_db::files::storage::NativeFs;
use zn_http_fetch::fulltext_sources::FullTextSettings;
use zn_http_fetch::http_client::UreqHttpBackend;
use zn_http_fetch::item_pdf::download_item_pdf;
pub use zn_mcp::mcp::tools::AddChoice;
use zn_mcp::mcp::tools::{AddLookupResult, ItemAdder, MAX_ADD_PDF_CONCURRENT, NOT_TRIED_MESSAGE};

/// Maximum concurrent online lookups during `add_items` phase 1.
pub const MAX_CONCURRENT_LOOKUPS: usize = 8;
/// Largest batch sent in one PubMed `efetch` or arXiv `id_list` request.
const MAX_BATCH_IDS: usize = 50;

/// For the PDF of a single paper.
const PDF_LIMIT: Duration = Duration::from_secs(45);

const NCBI_HOST: &str = "eutils.ncbi.nlm.nih.gov";
const ARXIV_HOST: &str = "export.arxiv.org";
const CROSSREF_HOST: &str = "api.crossref.org";

/// Per-host concurrency and minimum spacing rules for phase 1 lookups.
#[derive(Debug, Clone)]
pub struct HostRule {
    pub max_in_flight: usize,
    pub min_interval: Duration,
}

impl HostRule {
    fn for_host(host: &str, overrides: &HashMap<String, HostRule>) -> Self {
        if let Some(rule) = overrides.get(host) {
            return rule.clone();
        }
        match host {
            // NCBI allows ~3 req/s without an API key.
            NCBI_HOST => Self {
                max_in_flight: 1,
                min_interval: Duration::from_millis(350),
            },
            // arXiv asks for one request at a time with a pause between calls.
            ARXIV_HOST => Self {
                max_in_flight: 1,
                min_interval: Duration::from_millis(3_000),
            },
            // Avoid Crossref 429 bursts on bulk DOI batches.
            CROSSREF_HOST => Self {
                max_in_flight: 1,
                min_interval: Duration::from_millis(120),
            },
            _ => Self {
                max_in_flight: 2,
                min_interval: Duration::ZERO,
            },
        }
    }
}

struct LimiterState<T> {
    queue: VecDeque<(usize, String, T)>,
    in_flight: HashMap<String, usize>,
    next_allowed: HashMap<String, Instant>,
}

struct HostLimiter<T> {
    state: Mutex<LimiterState<T>>,
    cvar: Condvar,
    overrides: HashMap<String, HostRule>,
}

struct HostSlot<'a, T> {
    limiter: &'a HostLimiter<T>,
    host: String,
}

impl<T> Drop for HostSlot<'_, T> {
    fn drop(&mut self) {
        let rule = HostRule::for_host(&self.host, &self.limiter.overrides);
        let mut st = self
            .limiter
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(n) = st.in_flight.get_mut(&self.host) {
            *n = n.saturating_sub(1);
        }
        if !rule.min_interval.is_zero() {
            st.next_allowed
                .insert(self.host.clone(), Instant::now() + rule.min_interval);
        }
        self.limiter.cvar.notify_all();
    }
}

impl<T> HostLimiter<T> {
    fn new(tasks: Vec<(usize, String, T)>, overrides: HashMap<String, HostRule>) -> Self {
        Self {
            state: Mutex::new(LimiterState {
                queue: tasks.into_iter().collect(),
                in_flight: HashMap::new(),
                next_allowed: HashMap::new(),
            }),
            cvar: Condvar::new(),
            overrides,
        }
    }

    fn take_next(&self, deadline: Instant) -> Option<(usize, T, HostSlot<'_, T>)> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if st.queue.is_empty() {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                st.queue.clear();
                self.cvar.notify_all();
                return None;
            }

            let mut ready_pos = None;
            let mut earliest_wait: Option<Instant> = None;
            for (pos, (_, host, _)) in st.queue.iter().enumerate() {
                let rule = HostRule::for_host(host, &self.overrides);
                let active = st.in_flight.get(host).copied().unwrap_or(0);
                if active >= rule.max_in_flight {
                    continue;
                }
                if let Some(&allowed_at) = st.next_allowed.get(host)
                    && allowed_at > now
                {
                    earliest_wait = Some(earliest_wait.map_or(allowed_at, |e| e.min(allowed_at)));
                    continue;
                }
                ready_pos = Some(pos);
                break;
            }

            if let Some(pos) = ready_pos {
                let (idx, host, task) = st.queue.remove(pos).expect("checked index");
                *st.in_flight.entry(host.clone()).or_insert(0) += 1;
                return Some((
                    idx,
                    task,
                    HostSlot {
                        limiter: self,
                        host,
                    },
                ));
            }

            let wake_at = earliest_wait.map_or(deadline, |e| e.min(deadline));
            let wait = wake_at.saturating_duration_since(now);
            let (guard, _) = self
                .cvar
                .wait_timeout(st, wait.max(Duration::from_millis(1)))
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
    }
}

/// Execute `tasks` in parallel with a global concurrency cap, per-host rate limits, and a hard
/// deadline, returning one `Option<R>` per original position (`None` means not started in time).
fn run_limited<T, R>(
    tasks: Vec<(usize, String, T)>,
    total: usize,
    max_concurrent: usize,
    overrides: HashMap<String, HostRule>,
    deadline: Instant,
    run_one: &(dyn Fn(T, Instant) -> R + Sync),
) -> Vec<Option<R>>
where
    T: Send,
    R: Send,
{
    let mut slots: Vec<Option<R>> = (0..total).map(|_| None).collect();
    if tasks.is_empty() {
        return slots;
    }
    let workers = max_concurrent.max(1).min(tasks.len());
    let limiter = HostLimiter::new(tasks, overrides);
    let results: Mutex<Vec<(usize, R)>> = Mutex::new(Vec::new());

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let limiter = &limiter;
            let results = &results;
            scope.spawn(move || {
                while let Some((idx, task, _host_slot)) = limiter.take_next(deadline) {
                    let res = run_one(task, deadline);
                    results
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((idx, res));
                }
            });
        }
    });

    for (idx, res) in results.into_inner().unwrap_or_else(|e| e.into_inner()) {
        if let Some(slot) = slots.get_mut(idx) {
            *slot = Some(res);
        }
    }
    slots
}

#[derive(Debug, Clone)]
enum LookupTask {
    Identifier(ParsedId),
    Url(String),
}

impl LookupTask {
    fn host(&self) -> String {
        match self {
            Self::Identifier(p) => match p.kind {
                IdKind::Doi => "api.crossref.org".to_owned(),
                IdKind::Pmid => NCBI_HOST.to_owned(),
                IdKind::Pmcid => "www.ebi.ac.uk".to_owned(),
                IdKind::Arxiv => ARXIV_HOST.to_owned(),
                IdKind::Isbn => "openlibrary.org".to_owned(),
            },
            Self::Url(url) => ParsedUrl::parse(url)
                .map(|u| u.hostname.to_ascii_lowercase())
                .unwrap_or_default(),
        }
    }

    fn dedup_key(&self) -> String {
        match self {
            Self::Identifier(p) => format!("{:?}:{}", p.kind, p.id.to_ascii_lowercase()),
            Self::Url(url) => format!("url:{url}"),
        }
    }
}

fn classify_input(text: &str) -> Result<LookupTask, String> {
    let parsed = parse_identifiers(text);
    if let Some(id) = parsed.ids.into_iter().next() {
        return Ok(LookupTask::Identifier(id));
    }
    for token in parsed.unknown {
        let trimmed = token
            .trim_start_matches(['<', '"', '\''])
            .trim_end_matches(['>', '"', '\'', ',', ';']);
        if let Ok(url) = ParsedUrl::parse(trimmed)
            && matches!(url.scheme.as_str(), "http" | "https")
            && !url.hostname.is_empty()
        {
            return Ok(LookupTask::Url(trimmed.to_owned()));
        }
    }
    Err("not a recognised identifier (DOI, ISBN, PMID, PMCID, arXiv ID, or http(s) URL)".to_owned())
}

fn net_opts_until(base: &NetOptions, deadline: Instant) -> Option<NetOptions> {
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return None;
    }
    Some(NetOptions {
        timeout_ms: base.timeout_ms.min(rem.as_millis().max(1) as u64),
        // Allow one 429/transient retry (respecting Retry-After) only while enough time remains.
        retries: if rem.as_millis() >= 2_000 { base.retries } else { 0 },
        backoff_ms: base.backoff_ms,
    })
}

/// Outcome of resolving one `http(s)` page through the host's full web-connector pipeline
/// (installed plugins, site translators, built-in HTML metadata, and identifier enrichment).
pub enum PageLookupOutcome {
    /// A single item extracted from the page (may include `pdf_url`).
    Found(Map<String, Value>),
    /// A listing page (search results, issue contents); nothing is saved automatically.
    Choose(Vec<AddChoice>),
    NotFound,
    /// No paper metadata was found on the page (e.g. bare webpage / search results).
    NotFoundNote(String),
    Error(String),
}

/// Decoupled host hook for resolving `http(s)` paper pages without adding a dependency from
/// `zn-services` on `zn-wasm-runtime` (mirrors [`crate::connector_server::PluginMcpBridge`]).
pub trait PageResolver: Send + Sync {
    /// Resolve `url` using at most `timeout_ms` remaining from the phase 1 deadline.
    fn resolve_page(&self, url: &str, timeout_ms: u64) -> PageLookupOutcome;
}

/// Real `ItemAdder` backed by `zn-connector`'s identifier and URL metadata resolvers (and an
/// optional [`PageResolver`] so `http(s)` pages use site translators first).
pub struct ServiceItemAdder {
    http: Arc<dyn HttpBackend + Send + Sync>,
    page_resolver: Option<Arc<dyn PageResolver>>,
    /// Where to look for PDFs.
    fulltext: FullTextSettings,
    offline: bool,
    mailto: Option<String>,
    db_path: Option<String>,
    net_opts: NetOptions,
    max_concurrent: usize,
    host_overrides: HashMap<String, HostRule>,
}

impl ServiceItemAdder {
    /// Production adder: always uses `UreqHttpBackend::public_web()` so assistant-supplied
    /// addresses cannot reach loopback or private networks, and honors `ZN_OFFLINE=1`.
    pub fn public_web(db_path: Option<String>) -> Self {
        let offline = std::env::var("ZN_OFFLINE").as_deref() == Ok("1");
        let mailto = mailto_for(db_path.as_deref(), Some(&NativeFs));
        Self {
            http: Arc::new(UreqHttpBackend::public_web()),
            page_resolver: None,
            fulltext: FullTextSettings::default(),
            offline,
            mailto,
            db_path,
            net_opts: NetOptions {
                timeout_ms: 15_000,
                retries: 1,
                backoff_ms: 400,
            },
            max_concurrent: MAX_CONCURRENT_LOOKUPS,
            host_overrides: HashMap::new(),
        }
    }

    /// Attach the host's site-translator page resolver (checked after refusing private/local URLs).
    pub fn with_page_resolver(mut self, resolver: Option<Arc<dyn PageResolver>>) -> Self {
        self.page_resolver = resolver;
        self
    }

    /// Look for PDFs in the sources chosen in Settings.
    pub fn with_fulltext_settings(mut self, settings: FullTextSettings) -> Self {
        self.fulltext = settings;
        self
    }

    fn download_pdf(
        &self,
        item: &Map<String, Value>,
        link: Option<&str>,
        limit: Duration,
    ) -> Result<(String, Vec<u8>), String> {
        download_item_pdf(&*self.http, &self.fulltext, item, link, limit)
            .map(|pdf| (pdf_name_from_url(&pdf.url), pdf.bytes))
            .map_err(|error| error.unwrap_or_else(|| "No PDF was found for this item".to_owned()))
    }

    /// Construct with a custom HTTP backend (used by offline unit tests).
    pub fn with_http(
        http: Arc<dyn HttpBackend + Send + Sync>,
        offline: bool,
        db_path: Option<String>,
    ) -> Self {
        Self {
            http,
            page_resolver: None,
            fulltext: FullTextSettings::default(),
            offline,
            mailto: None,
            db_path,
            net_opts: NetOptions {
                timeout_ms: 5_000,
                retries: 0,
                backoff_ms: 0,
            },
            max_concurrent: MAX_CONCURRENT_LOOKUPS,
            host_overrides: HashMap::new(),
        }
    }

    #[cfg(test)]
    fn with_host_rules(mut self, rules: HashMap<String, HostRule>) -> Self {
        self.host_overrides = rules;
        self
    }

    fn run_single_task(&self, task: &LookupTask, deadline: Instant) -> AddLookupResult {
        let Some(opts) = net_opts_until(&self.net_opts, deadline) else {
            return AddLookupResult::Error(NOT_TRIED_MESSAGE.to_owned());
        };
        match task {
            LookupTask::Identifier(p) => {
                match fetch_by_identifier(&*self.http, p, self.mailto.as_deref(), &opts) {
                    Ok(Some(item)) => AddLookupResult::Found(item),
                    Ok(None) => AddLookupResult::NotFound,
                    Err(e) => AddLookupResult::Error(e.to_string()),
                }
            }
            LookupTask::Url(url) => {
                // Always refuse loopback/private hosts before handing a URL to any resolver.
                if let Ok(parsed) = ParsedUrl::parse(url)
                    && is_private_host(&parsed.hostname)
                {
                    return AddLookupResult::Error(format!(
                        "refused local or private address: {}",
                        parsed.hostname
                    ));
                }
                if let Some(resolver) = &self.page_resolver {
                    return match resolver.resolve_page(url, opts.timeout_ms) {
                        PageLookupOutcome::Found(item) => AddLookupResult::Found(item),
                        PageLookupOutcome::Choose(choices) => AddLookupResult::Choose(choices),
                        PageLookupOutcome::NotFound => AddLookupResult::NotFound,
                        PageLookupOutcome::NotFoundNote(note) => {
                            AddLookupResult::NotFoundNote(note)
                        }
                        PageLookupOutcome::Error(msg) => AddLookupResult::Error(msg),
                    };
                }
                match fetch_url_metadata(&*self.http, url, self.mailto.as_deref(), &opts, true) {
                    Ok(resolved) => {
                        let mut item = resolved.item;
                        if !item.contains_key("pdf_url")
                            && let Some(pdf_url) = resolved.extracted.pdf_url
                        {
                            item.insert("pdf_url".to_owned(), Value::String(pdf_url));
                        }
                        let has_title = item
                            .get("title")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty());
                        if has_title {
                            AddLookupResult::Found(item)
                        } else {
                            AddLookupResult::NotFound
                        }
                    }
                    Err(e) => match e {
                        zn_base::error::CoreError::Http { status: 404, .. } => {
                            AddLookupResult::NotFound
                        }
                        other => AddLookupResult::Error(other.to_string()),
                    },
                }
            }
        }
    }

    fn run_batched_group(
        &self,
        ids: &[(String, Vec<usize>)],
        host: &str,
        deadline: Instant,
        is_pubmed: bool,
        out: &mut [Option<AddLookupResult>],
    ) {
        if ids.is_empty() {
            return;
        }
        let rule = HostRule::for_host(host, &self.host_overrides);
        let mut next_allowed = Instant::now();
        for chunk in ids.chunks(MAX_BATCH_IDS) {
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            if next_allowed > now {
                let wait_until = next_allowed.min(deadline);
                if wait_until >= deadline {
                    return;
                }
                std::thread::sleep(wait_until.saturating_duration_since(now));
            }
            let Some(opts) = net_opts_until(&self.net_opts, deadline) else {
                return;
            };
            let batch_ids: Vec<String> = chunk.iter().map(|(id, _)| id.clone()).collect();
            let res = if is_pubmed {
                fetch_pubmed_batch(&*self.http, &batch_ids, self.mailto.as_deref(), &opts)
            } else {
                fetch_arxiv_batch(&*self.http, &batch_ids, &opts)
            };
            next_allowed = Instant::now() + rule.min_interval;
            match res {
                Ok(map) => {
                    for (id, indices) in chunk {
                        let entry = match map.get(id) {
                            Some(item) => AddLookupResult::Found(item.clone()),
                            None => AddLookupResult::NotFound,
                        };
                        for &idx in indices {
                            out[idx] = Some(entry.clone());
                        }
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    for (_, indices) in chunk {
                        for &idx in indices {
                            out[idx] = Some(AddLookupResult::Error(msg.clone()));
                        }
                    }
                }
            }
        }
    }
}

impl ItemAdder for ServiceItemAdder {
    fn lookup_batch(&self, inputs: &[String], deadline_ms: u64) -> Vec<AddLookupResult> {
        if self.offline {
            return vec![
                AddLookupResult::Error(
                    "offline mode is enabled (ZN_OFFLINE=1); cannot look up items online"
                        .to_owned(),
                );
                inputs.len()
            ];
        }
        let deadline = Instant::now() + Duration::from_millis(deadline_ms);
        let mut out: Vec<Option<AddLookupResult>> = (0..inputs.len()).map(|_| None).collect();
        let mut pmid_groups: HashMap<String, Vec<usize>> = HashMap::new();
        let mut arxiv_groups: HashMap<String, Vec<usize>> = HashMap::new();
        let mut other_order: Vec<String> = Vec::new();
        let mut other_tasks: HashMap<String, (LookupTask, Vec<usize>)> = HashMap::new();

        for (idx, text) in inputs.iter().enumerate() {
            match classify_input(text) {
                Ok(LookupTask::Identifier(p)) if p.kind == IdKind::Pmid => {
                    pmid_groups.entry(p.id).or_default().push(idx);
                }
                Ok(LookupTask::Identifier(p)) if p.kind == IdKind::Arxiv => {
                    arxiv_groups.entry(p.id).or_default().push(idx);
                }
                Ok(task) => {
                    let key = task.dedup_key();
                    if let Some((_, indices)) = other_tasks.get_mut(&key) {
                        indices.push(idx);
                    } else {
                        other_order.push(key.clone());
                        other_tasks.insert(key, (task, vec![idx]));
                    }
                }
                Err(msg) => {
                    out[idx] = Some(AddLookupResult::Error(msg));
                }
            }
        }

        // Run batched PubMed/arXiv lookups in parallel alongside the per-host limited queue.
        let pmid_list: Vec<(String, Vec<usize>)> = pmid_groups.into_iter().collect();
        let arxiv_list: Vec<(String, Vec<usize>)> = arxiv_groups.into_iter().collect();
        let unique_other: Vec<(usize, String, LookupTask)> = other_order
            .iter()
            .enumerate()
            .filter_map(|(pos, key)| {
                other_tasks
                    .get(key)
                    .map(|(task, _)| (pos, task.host(), task.clone()))
            })
            .collect();

        let mut pmid_out: Vec<Option<AddLookupResult>> = (0..inputs.len()).map(|_| None).collect();
        let mut arxiv_out: Vec<Option<AddLookupResult>> = (0..inputs.len()).map(|_| None).collect();
        let other_results = std::thread::scope(|scope| {
            let pmid_handle = (!pmid_list.is_empty()).then(|| {
                let target = &mut pmid_out;
                scope.spawn(move || {
                    self.run_batched_group(&pmid_list, NCBI_HOST, deadline, true, target);
                })
            });
            let arxiv_handle = (!arxiv_list.is_empty()).then(|| {
                let target = &mut arxiv_out;
                scope.spawn(move || {
                    self.run_batched_group(&arxiv_list, ARXIV_HOST, deadline, false, target);
                })
            });
            let other_res = run_limited(
                unique_other,
                other_order.len(),
                self.max_concurrent,
                self.host_overrides.clone(),
                deadline,
                &|task, dl| self.run_single_task(&task, dl),
            );
            if let Some(h) = pmid_handle {
                let _ = h.join();
            }
            if let Some(h) = arxiv_handle {
                let _ = h.join();
            }
            other_res
        });

        for (pos, key) in other_order.into_iter().enumerate() {
            if let Some((_, indices)) = other_tasks.remove(&key) {
                let res = other_results
                    .get(pos)
                    .and_then(Clone::clone)
                    .unwrap_or_else(|| AddLookupResult::Error(NOT_TRIED_MESSAGE.to_owned()));
                for idx in indices {
                    out[idx] = Some(res.clone());
                }
            }
        }
        for (idx, val) in pmid_out.into_iter().enumerate() {
            if let Some(v) = val {
                out[idx] = Some(v);
            }
        }
        for (idx, val) in arxiv_out.into_iter().enumerate() {
            if let Some(v) = val {
                out[idx] = Some(v);
            }
        }

        out.into_iter()
            .map(|slot| slot.unwrap_or_else(|| AddLookupResult::Error(NOT_TRIED_MESSAGE.to_owned())))
            .collect()
    }

    fn fetch_pdf(
        &self,
        item: &Map<String, Value>,
        pdf_url: Option<&str>,
    ) -> Result<(String, Vec<u8>), String> {
        if self.offline {
            return Err("offline mode is enabled (ZN_OFFLINE=1); cannot download PDF".to_owned());
        }
        self.download_pdf(item, pdf_url, PDF_LIMIT)
    }

    fn fetch_pdfs_batch(
        &self,
        targets: &[(String, Map<String, Value>, Option<String>)],
        deadline_ms: u64,
    ) -> Vec<Result<(String, Vec<u8>), String>> {
        if self.offline {
            return vec![
                Err("offline mode is enabled (ZN_OFFLINE=1); cannot download PDF".to_owned());
                targets.len()
            ];
        }
        let deadline = Instant::now() + Duration::from_millis(deadline_ms);
        let tasks: Vec<(usize, String, (Map<String, Value>, Option<String>))> = targets
            .iter()
            .enumerate()
            .map(|(idx, (_, item, pdf_url))| {
                let host = pdf_url
                    .as_deref()
                    .and_then(|u| ParsedUrl::parse(u).ok())
                    .map(|u| u.hostname.to_ascii_lowercase())
                    .unwrap_or_default();
                (idx, host, (item.clone(), pdf_url.clone()))
            })
            .collect();
        let results = run_limited(
            tasks,
            targets.len(),
            MAX_ADD_PDF_CONCURRENT,
            self.host_overrides.clone(),
            deadline,
            &|(item, pdf_url), dl| {
                let left = dl.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(NOT_TRIED_MESSAGE.to_owned());
                }
                self.download_pdf(&item, pdf_url.as_deref(), left)
            },
        );
        results
            .into_iter()
            .map(|slot| slot.unwrap_or_else(|| Err(NOT_TRIED_MESSAGE.to_owned())))
            .collect()
    }

    fn store_pdf(
        &self,
        db: &dyn zn_base::traits::SqlBackend,
        parent_key: &str,
        name: &str,
        bytes: &[u8],
    ) -> Result<String, String> {
        store_pdf(db, self.db_path.as_deref(), parent_key, name, bytes)
    }
}

/// Stores a downloaded PDF as a file of `parent_key` and returns the key of the attachment.
pub(crate) fn store_pdf(
    db: &dyn zn_base::traits::SqlBackend,
    db_path: Option<&str>,
    parent_key: &str,
    name: &str,
    bytes: &[u8],
) -> Result<String, String> {
    let env = AddFileEnv::native(db_path);
    let req = AddFileRequest {
        mode: Some("imported_file".into()),
        name: Some(name.to_owned()),
        content_type: Some("application/pdf".into()),
        parent_key: Some(parent_key.to_owned()),
        ..Default::default()
    };
    add_file_with(db, &NativeFs, &req, Some(bytes), &env)
        .map_err(|e| format!("Could not store the PDF: {e}"))
        .and_then(|detail| {
            detail
                .data
                .get("key")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| "Could not store the PDF: missing attachment key".to_owned())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zn_base::error::{CoreError, CoreResult};
    use zn_base::traits::{HttpRequest, HttpResponse};

    struct RecordedHttp {
        calls: Mutex<Vec<String>>,
        handler: Box<dyn Fn(&str) -> CoreResult<HttpResponse> + Send + Sync>,
    }

    impl RecordedHttp {
        fn new(handler: impl Fn(&str) -> CoreResult<HttpResponse> + Send + Sync + 'static) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                handler: Box::new(handler),
            }
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl HttpBackend for RecordedHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            self.calls.lock().unwrap().push(req.url.clone());
            (self.handler)(&req.url)
        }
    }

    #[test]
    fn offline_mode_makes_no_requests() {
        let http = Arc::new(RecordedHttp::new(|_| Err(CoreError::Io("should not run".into()))));
        let adder = ServiceItemAdder::with_http(http.clone(), true, None);
        let res = adder.lookup_batch(&["10.1000/abc".to_owned(), "PMID: 123".to_owned()], 5_000);
        assert!(http.calls().is_empty());
        assert_eq!(res.len(), 2);
        for r in res {
            assert!(matches!(r, AddLookupResult::Error(msg) if msg.contains("offline")));
        }
    }

    #[test]
    fn local_addresses_are_refused_by_public_web_backend() {
        let adder = ServiceItemAdder::public_web(None);
        let res = adder.lookup_batch(
            &[
                "http://127.0.0.1:23120/api/items".to_owned(),
                "http://localhost:23120/api/items".to_owned(),
            ],
            5_000,
        );
        assert_eq!(res.len(), 2);
        for (input, r) in ["127.0.0.1", "localhost"].into_iter().zip(res) {
            assert!(
                matches!(r, AddLookupResult::Error(_)),
                "expected refusal for {input}, got {r:?}"
            );
        }
    }

    #[test]
    fn run_limited_preserves_order_caps_concurrency_and_respects_per_host_rules() {
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let host_active = AtomicUsize::new(0);
        let host_peak = AtomicUsize::new(0);
        let last_finish: Mutex<Option<Instant>> = Mutex::new(None);
        let gap_ok = Mutex::new(true);

        let mut tasks = Vec::new();
        for i in 0..16 {
            let host = if i < 4 {
                "slow.host".to_owned()
            } else {
                format!("h{i}.example")
            };
            tasks.push((i, host, i));
        }
        let mut rules = HashMap::new();
        rules.insert(
            "slow.host".to_owned(),
            HostRule {
                max_in_flight: 1,
                min_interval: Duration::from_millis(35),
            },
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let out = run_limited(tasks, 16, 8, rules, deadline, &|i, _| {
            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(cur, Ordering::SeqCst);
            if i < 4 {
                let hc = host_active.fetch_add(1, Ordering::SeqCst) + 1;
                host_peak.fetch_max(hc, Ordering::SeqCst);
                if let Some(prev) = *last_finish.lock().unwrap()
                    && Instant::now().saturating_duration_since(prev) < Duration::from_millis(25)
                {
                    *gap_ok.lock().unwrap() = false;
                }
                std::thread::sleep(Duration::from_millis(10));
                *last_finish.lock().unwrap() = Some(Instant::now());
                host_active.fetch_sub(1, Ordering::SeqCst);
            } else {
                // Finish in reverse order so out-of-order completion is exercised.
                std::thread::sleep(Duration::from_millis((16 - i) as u64 * 4));
            }
            active.fetch_sub(1, Ordering::SeqCst);
            i * 10
        });

        assert!(peak.load(Ordering::SeqCst) <= 8, "peak={}", peak.load(Ordering::SeqCst));
        assert_eq!(host_peak.load(Ordering::SeqCst), 1);
        assert!(*gap_ok.lock().unwrap(), "per-host min_interval was not respected");
        for i in 0..16 {
            assert_eq!(out[i], Some(i * 10));
        }
    }

    #[test]
    fn run_limited_deadline_marks_unreached_entries_as_none() {
        let tasks = vec![
            (0, "a.example".to_owned(), 0usize),
            (1, "a.example".to_owned(), 1usize),
            (2, "a.example".to_owned(), 2usize),
        ];
        let mut rules = HashMap::new();
        rules.insert(
            "a.example".to_owned(),
            HostRule {
                max_in_flight: 1,
                min_interval: Duration::from_millis(200),
            },
        );
        let deadline = Instant::now() + Duration::from_millis(120);
        let out = run_limited(tasks, 3, 8, rules, deadline, &|i, _| {
            std::thread::sleep(Duration::from_millis(30));
            i
        });
        assert_eq!(out[0], Some(0));
        assert!(out[2].is_none(), "expected deadline to skip later task: {out:?}");
    }

    #[test]
    fn crossref_host_rule_throttles_to_one_request_with_interval() {
        let rule = HostRule::for_host(CROSSREF_HOST, &HashMap::new());
        assert_eq!(rule.max_in_flight, 1);
        assert!(rule.min_interval >= Duration::from_millis(100));
    }

    #[test]
    fn pubmed_and_arxiv_ids_are_batched_into_one_request_each() {
        let http = Arc::new(RecordedHttp::new(|url| {
            let body = if url.contains("eutils.ncbi.nlm.nih.gov") {
                "<PubmedArticleSet>
                  <PubmedArticle><MedlineCitation><PMID>111</PMID><Article><ArticleTitle>First PM</ArticleTitle></Article></MedlineCitation></PubmedArticle>
                  <PubmedArticle><MedlineCitation><PMID>222</PMID><Article><ArticleTitle>Second PM</ArticleTitle></Article></MedlineCitation></PubmedArticle>
                </PubmedArticleSet>"
            } else if url.contains("export.arxiv.org") {
                "<feed>
                  <entry><id>http://arxiv.org/abs/2101.01234v2</id><title>First arXiv</title></entry>
                  <entry><id>http://arxiv.org/abs/1706.03762v5</id><title>Second arXiv</title></entry>
                </feed>"
            } else {
                ""
            };
            Ok(HttpResponse {
                status: 200,
                headers: Default::default(),
                body: body.as_bytes().to_vec(),
            })
        }));
        let adder = ServiceItemAdder::with_http(http.clone(), false, None).with_host_rules(
            HashMap::from([
                (NCBI_HOST.to_owned(), HostRule { max_in_flight: 1, min_interval: Duration::ZERO }),
                (ARXIV_HOST.to_owned(), HostRule { max_in_flight: 1, min_interval: Duration::ZERO }),
            ]),
        );
        let res = adder.lookup_batch(
            &[
                "PMID: 111".to_owned(),
                "arXiv:2101.01234".to_owned(),
                "222".to_owned(),
                "https://arxiv.org/abs/1706.03762v5".to_owned(),
            ],
            5_000,
        );
        let calls = http.calls();
        assert_eq!(calls.iter().filter(|u| u.contains("eutils.ncbi.nlm.nih.gov")).count(), 1, "{calls:?}");
        assert_eq!(calls.iter().filter(|u| u.contains("export.arxiv.org")).count(), 1, "{calls:?}");
        assert!(matches!(&res[0], AddLookupResult::Found(m) if m["title"] == "First PM"));
        assert!(matches!(&res[1], AddLookupResult::Found(m) if m["title"] == "First arXiv"));
        assert!(matches!(&res[2], AddLookupResult::Found(m) if m["title"] == "Second PM"));
        assert!(matches!(&res[3], AddLookupResult::Found(m) if m["title"] == "Second arXiv"));
    }
}
