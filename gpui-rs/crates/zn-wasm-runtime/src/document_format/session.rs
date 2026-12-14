//! Opened documents backed by a plugin's `document-format` component (desktop builds only).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock};
use std::thread::{self, Thread};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use wasmtime::component::{
    ComponentNamedList, ComponentType, Func, Instance, InstancePre, Lift, Lower,
};
use wasmtime::{Store, Trap};

use super::{DocumentFormatError, DocumentFormatRegistration};
use crate::sandbox::{
    ComponentImportDispatcher, ComponentImportError, ComponentStoreState, WasmSandboxEngine,
    strip_iface_version,
};

/// How many instances of the plugin one document may use at once (so that, say, thumbnails
/// keep drawing while the page in view is drawn). Documents above
/// [`SINGLE_INSTANCE_ABOVE_BYTES`] get one, since every instance holds its own copy of the file.
pub const MAX_INSTANCES_PER_DOCUMENT: usize = 2;
/// Files larger than this are opened in a single instance.
pub const SINGLE_INSTANCE_ABOVE_BYTES: usize = 128 << 20;
/// Time limit for `open`.
pub const OPEN_DEADLINE: Duration = Duration::from_secs(60);
/// Time limit for every other call.
pub const CALL_DEADLINE: Duration = Duration::from_secs(20);
/// Linear-memory limit of one instance (the file itself plus decoding buffers).
pub const INSTANCE_MEMORY_LIMIT_BYTES: usize = 1 << 30;
/// Largest page image Zinc asks for or accepts, per side and in pixels.
pub const MAX_RENDER_SIDE: u32 = 16_384;
pub const MAX_RENDER_PIXELS: u64 = 40_000_000;
/// After this many crashed or timed-out calls, a document stops making new instances.
const MAX_RESTARTS: u32 = 8;
/// Pages per `page-words` / `page-links` call, so that one call stays well inside its deadline.
const PAGES_PER_CALL: usize = 32;
const MAX_PAGES: usize = 100_000;
const MAX_WORDS_PER_PAGE: usize = 100_000;
const MAX_WORD_CHARS: usize = 512;
const MAX_LINKS_PER_PAGE: usize = 5_000;
const MAX_OUTLINE_ENTRIES: usize = 20_000;
const MAX_OUTLINE_LEVEL: u32 = 32;
const MAX_TITLE_CHARS: usize = 500;
const MAX_URI_CHARS: usize = 4_096;
/// How often the deadline clock advances while a call runs.
const TICK: Duration = Duration::from_millis(50);

const DOCUMENT_FORMAT_INTERFACE: &str = "zinc:plugin/document-format";

// ---- the WIT records of `format.wit`, field for field (names and order must match) ----

/// Size of a page in PDF points (1/72 inch), as shown.
#[derive(ComponentType, Lift, Debug, Clone, Copy, PartialEq)]
#[component(record)]
pub struct PageSize {
    pub width: f32,
    pub height: f32,
}

#[derive(ComponentType, Lift, Debug, Clone, PartialEq)]
#[component(record)]
pub struct DocumentInfo {
    pub pages: Vec<PageSize>,
    pub title: Option<String>,
}

/// One drawn page: `width * height` pixels, 4 bytes each (red, green, blue, alpha), rows from the
/// top.
#[derive(ComponentType, Lift, Clone, PartialEq)]
#[component(record)]
pub struct PageImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for PageImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.rgba.len())
            .finish()
    }
}

/// A word on a page. The box is in fractions of the page (0..1 from the top left corner).
#[derive(ComponentType, Lift, Debug, Clone, PartialEq)]
#[component(record)]
pub struct Word {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub line: u32,
}

#[derive(ComponentType, Lift, Debug, Clone, PartialEq)]
#[component(record)]
pub struct PageText {
    pub page: u32,
    pub words: Vec<Word>,
}

#[derive(ComponentType, Lift, Debug, Clone, PartialEq)]
#[component(record)]
pub struct OutlineEntry {
    pub title: String,
    pub level: u32,
    pub page: u32,
    pub y: Option<f32>,
}

#[derive(ComponentType, Lift, Debug, Clone, Copy, PartialEq)]
#[component(record)]
pub struct PageTarget {
    pub page: u32,
    pub y: Option<f32>,
}

#[derive(ComponentType, Lift, Debug, Clone, PartialEq)]
#[component(variant)]
pub enum LinkTarget {
    #[component(name = "uri")]
    Uri(String),
    #[component(name = "page")]
    Page(PageTarget),
}

/// A link area on a page, in fractions of the page like [`Word`].
#[derive(ComponentType, Lift, Debug, Clone, PartialEq)]
#[component(record)]
pub struct Link {
    pub page: u32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub target: LinkTarget,
}

/// `types.error` of the WIT package.
#[derive(ComponentType, Lift, Debug, Clone, PartialEq)]
#[component(variant)]
enum WitError {
    #[component(name = "not-found")]
    NotFound(String),
    #[component(name = "invalid-argument")]
    InvalidArgument(String),
    #[component(name = "permission-denied")]
    PermissionDenied(String),
    #[component(name = "read-only")]
    ReadOnly(String),
    #[component(name = "conflict")]
    Conflict(String),
    #[component(name = "limit-exceeded")]
    LimitExceeded(String),
    #[component(name = "timeout")]
    Timeout,
    #[component(name = "cancelled")]
    Cancelled,
    #[component(name = "unavailable")]
    Unavailable(String),
    #[component(name = "internal")]
    Internal(String),
}

impl From<WitError> for DocumentFormatError {
    fn from(e: WitError) -> Self {
        let short = |m: String| m.chars().take(300).collect::<String>();
        match e {
            WitError::NotFound(m) | WitError::InvalidArgument(m) => Self::Invalid(short(m)),
            WitError::Unavailable(m) => Self::Unsupported(short(m)),
            WitError::Timeout => Self::TimedOut,
            WitError::Cancelled => Self::Failed("cancelled".to_owned()),
            WitError::LimitExceeded(m) => {
                Self::Failed(format!("a limit was reached ({})", short(m)))
            }
            WitError::PermissionDenied(m)
            | WitError::ReadOnly(m)
            | WitError::Conflict(m)
            | WitError::Internal(m) => Self::Failed(short(m)),
        }
    }
}

// ---- the engine and its deadline clock ----

struct FormatEngine {
    sandbox: WasmSandboxEngine,
    /// Calls running now. The clock thread sleeps while this is zero.
    active: Arc<AtomicUsize>,
    clock: Thread,
}

/// Marks a call as running, so that the deadline clock ticks.
struct Running<'a>(&'a FormatEngine);

impl FormatEngine {
    fn start() -> Result<Self, String> {
        let sandbox = WasmSandboxEngine::for_document_formats().map_err(|e| format!("{e:#}"))?;
        let active = Arc::new(AtomicUsize::new(0));
        let engine = sandbox.engine().clone();
        let running = active.clone();
        let clock = thread::Builder::new()
            .name("zinc-document-deadlines".to_owned())
            .spawn(move || {
                loop {
                    if running.load(Ordering::Acquire) == 0 {
                        thread::park();
                        continue;
                    }
                    thread::sleep(TICK);
                    engine.increment_epoch();
                }
            })
            .map_err(|e| format!("could not start the deadline clock: {e}"))?
            .thread()
            .clone();
        Ok(Self {
            sandbox,
            active,
            clock,
        })
    }

    fn running(&self) -> Running<'_> {
        self.active.fetch_add(1, Ordering::AcqRel);
        self.clock.unpark();
        Running(self)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

static ENGINE: OnceLock<Result<Arc<FormatEngine>, String>> = OnceLock::new();

fn engine() -> Result<Arc<FormatEngine>, DocumentFormatError> {
    ENGINE
        .get_or_init(|| FormatEngine::start().map(Arc::new))
        .clone()
        .map_err(|e| {
            log::error!("document formats: {e}");
            DocumentFormatError::Unavailable("the plugin engine could not start".to_owned())
        })
}

// ---- compiled components, shared by every document of a plugin ----

struct LoadedComponent {
    plugin_id: String,
    pre: InstancePre<ComponentStoreState>,
    res_ids: Arc<HashMap<String, u32>>,
    /// The exported interface's full name, version included.
    export_name: String,
}

type FileStamp = (Option<SystemTime>, u64);

static COMPONENTS: LazyLock<Mutex<HashMap<PathBuf, (FileStamp, Arc<LoadedComponent>)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn load_component(
    engine: &FormatEngine,
    reg: &DocumentFormatRegistration,
) -> Result<Arc<LoadedComponent>, DocumentFormatError> {
    let meta = std::fs::metadata(&reg.wasm_path).map_err(|e| {
        log::error!(
            "document formats: {} has no program file at {}: {e}",
            reg.plugin_id,
            reg.wasm_path.display()
        );
        DocumentFormatError::Unavailable(format!(
            "the {} extension is missing files",
            reg.plugin_name
        ))
    })?;
    let stamp: FileStamp = (meta.modified().ok(), meta.len());

    // Held while compiling, so two documents opened at once compile the plugin only once.
    let mut cache = lock(&COMPONENTS);
    if let Some((s, c)) = cache.get(&reg.wasm_path) {
        if *s == stamp && c.plugin_id == reg.plugin_id {
            return Ok(c.clone());
        }
    }

    let fail = |what: &str, e: &dyn std::fmt::Display| {
        log::error!("document formats: {} {what}: {e}", reg.plugin_id);
        DocumentFormatError::Unavailable(format!(
            "the {} extension could not be started",
            reg.plugin_name
        ))
    };
    let comp = engine
        .sandbox
        .load_component_cached(&reg.wasm_path, &reg.cwasm_path)
        .map_err(|e| fail("failed to compile", &format!("{e:#}")))?;
    let export_name = comp
        .component_type()
        .exports(engine.sandbox.engine())
        .map(|(name, _)| name.to_owned())
        .find(|name| strip_iface_version(name) == DOCUMENT_FORMAT_INTERFACE)
        .ok_or_else(|| fail("does not export", &DOCUMENT_FORMAT_INTERFACE))?;
    let (pre, res_ids) = engine
        .sandbox
        .pre_instantiate(&reg.plugin_id, &comp)
        .map_err(|e| fail("failed to link", &format!("{e:#}")))?;

    let loaded = Arc::new(LoadedComponent {
        plugin_id: reg.plugin_id.clone(),
        pre,
        res_ids,
        export_name,
    });
    cache.insert(reg.wasm_path.clone(), (stamp, loaded.clone()));
    Ok(loaded)
}

/// Forgets compiled components, for example after a plugin was removed or updated. Documents that
/// are open keep working with what they have.
pub fn forget_compiled_components() {
    lock(&COMPONENTS).clear();
}

// ---- host imports: a document format only gets the log ----

struct FormatImports;

impl ComponentImportDispatcher for FormatImports {
    fn call_import(
        &self,
        plugin_id: &str,
        iface: &str,
        func: &str,
        args: &[Value],
    ) -> Result<Value, ComponentImportError> {
        let text = |i: usize| -> String {
            args.get(i)
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(2_000)
                .collect()
        };
        match (iface, func) {
            ("zinc:plugin/log", "write") => {
                let level = match args.first().and_then(Value::as_str) {
                    Some("error") => log::Level::Error,
                    Some("warn") => log::Level::Warn,
                    Some("info") => log::Level::Info,
                    _ => log::Level::Debug,
                };
                log::log!(target: "zinc_plugin", level, "[{plugin_id}] {}", text(1));
                Ok(Value::Null)
            }
            ("zinc:plugin/log", "write-error") => {
                log::warn!(target: "zinc_plugin", "[{plugin_id}] {}", text(0));
                Ok(Value::Null)
            }
            ("zinc:plugin/log", "debug-enabled") => Ok(Value::Bool(
                log::log_enabled!(target: "zinc_plugin", log::Level::Debug),
            )),
            _ => Err(ComponentImportError::unavailable(
                "a document format can only write to the log",
            )),
        }
    }
}

// ---- one instance ----

struct Slot {
    store: Store<ComponentStoreState>,
    open: Func,
    render_page: Func,
    page_words: Func,
    outline: Func,
    page_links: Func,
}

/// Why a call failed: the plugin answered with an error (the instance stays usable), or the call
/// trapped or ran out of time (the instance is thrown away).
enum CallFailure {
    Answered(WitError),
    Trapped(wasmtime::Error),
}

impl Slot {
    fn new(engine: &FormatEngine, comp: &LoadedComponent) -> Result<Self, DocumentFormatError> {
        let fail = |e: &dyn std::fmt::Display| {
            log::error!("document formats: {} could not start: {e}", comp.plugin_id);
            DocumentFormatError::Failed("the reader could not be started".to_owned())
        };
        let (mut store, instance) = engine
            .sandbox
            .instantiate_raw(
                &comp.plugin_id,
                &comp.pre,
                comp.res_ids.clone(),
                INSTANCE_MEMORY_LIMIT_BYTES,
                Arc::new(FormatImports),
            )
            .map_err(|e| fail(&format!("{e:#}")))?;
        let iface = instance
            .get_export_index(&mut store, None, &comp.export_name)
            .ok_or_else(|| fail(&"no document-format export"))?;
        let mut func = |name: &str| -> Result<Func, DocumentFormatError> {
            get_func(&instance, &mut store, &iface, name)
                .ok_or_else(|| fail(&format!("no '{name}' function")))
        };
        let open = func("open")?;
        let render_page = func("render-page")?;
        let page_words = func("page-words")?;
        let outline = func("outline")?;
        let page_links = func("page-links")?;
        Ok(Self {
            store,
            open,
            render_page,
            page_words,
            outline,
            page_links,
        })
    }

    fn call<P, R>(
        &mut self,
        engine: &FormatEngine,
        func: Func,
        deadline: Duration,
        params: P,
    ) -> Result<R, CallFailure>
    where
        P: ComponentNamedList + Lower,
        R: Lift + 'static,
    {
        let typed = func
            .typed::<P, (Result<R, WitError>,)>(&self.store)
            .map_err(CallFailure::Trapped)?;
        self.store.data_mut().reset_import_calls();
        let ticks = (deadline.as_millis() / TICK.as_millis()).max(1) as u64;
        self.store.set_epoch_deadline(ticks);
        let _running = engine.running();
        match typed.call(&mut self.store, params) {
            Ok((Ok(value),)) => Ok(value),
            Ok((Err(e),)) => Err(CallFailure::Answered(e)),
            Err(e) => Err(CallFailure::Trapped(e)),
        }
    }
}

fn get_func(
    instance: &Instance,
    store: &mut Store<ComponentStoreState>,
    iface: &wasmtime::component::ComponentExportIndex,
    name: &str,
) -> Option<Func> {
    let idx = instance.get_export_index(&mut *store, Some(iface), name)?;
    instance.get_func(&mut *store, idx)
}

fn describe_trap(plugin_id: &str, what: &str, e: &wasmtime::Error) -> DocumentFormatError {
    if e.downcast_ref::<Trap>() == Some(&Trap::Interrupt) {
        log::warn!("document formats: {plugin_id} {what} ran out of time");
        DocumentFormatError::TimedOut
    } else {
        log::warn!("document formats: {plugin_id} {what} stopped: {e:#}");
        let reason = match e.downcast_ref::<Trap>() {
            Some(Trap::UnreachableCodeReached) => "it stopped unexpectedly",
            Some(Trap::MemoryOutOfBounds) => "it read outside its memory",
            Some(_) => "it stopped unexpectedly",
            None if format!("{e:#}").contains("memory") => "it ran out of memory",
            None => "it stopped unexpectedly",
        };
        DocumentFormatError::Failed(reason.to_owned())
    }
}

// ---- documents ----

struct Pool {
    idle: Vec<Slot>,
    /// Instances in existence (idle or lent out).
    live: usize,
    restarts: u32,
}

struct Inner {
    registration: Arc<DocumentFormatRegistration>,
    engine: Arc<FormatEngine>,
    component: Arc<LoadedComponent>,
    bytes: Arc<Vec<u8>>,
    info: DocumentInfo,
    max_instances: usize,
    pool: Mutex<Pool>,
    returned: Condvar,
}

/// One document opened by a format plugin. Cheap to clone; every clone uses the same instances.
/// Calls may come from any thread; up to [`MAX_INSTANCES_PER_DOCUMENT`] run at the same time.
#[derive(Clone)]
pub struct DocumentSession {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for DocumentSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocumentSession")
            .field("plugin_id", &self.inner.registration.plugin_id)
            .field("pages", &self.inner.info.pages.len())
            .field("bytes", &self.inner.bytes.len())
            .finish()
    }
}

impl DocumentSession {
    /// Opens `bytes` with the plugin of `registration`. Slow (it compiles the plugin the first
    /// time and parses the file): call it off the UI thread.
    pub fn open(
        registration: Arc<DocumentFormatRegistration>,
        bytes: Arc<Vec<u8>>,
    ) -> Result<Self, DocumentFormatError> {
        if bytes.len() as u64 > registration.config.max_file_bytes {
            return Err(DocumentFormatError::TooLarge {
                limit_mb: registration.config.max_file_bytes / (1024 * 1024),
            });
        }
        let engine = engine()?;
        let component = load_component(&engine, &registration)?;
        let mut slot = Slot::new(&engine, &component)?;
        let open = slot.open;
        let info: DocumentInfo = slot
            .call(&engine, open, OPEN_DEADLINE, (bytes.as_slice(),))
            .map_err(|f| match f {
                CallFailure::Answered(e) => e.into(),
                CallFailure::Trapped(e) => describe_trap(&registration.plugin_id, "open", &e),
            })?;
        let info = clean_info(info)?;
        let max_instances = if bytes.len() > SINGLE_INSTANCE_ABOVE_BYTES {
            1
        } else {
            MAX_INSTANCES_PER_DOCUMENT
        };
        Ok(Self {
            inner: Arc::new(Inner {
                registration,
                engine,
                component,
                bytes,
                info,
                max_instances,
                pool: Mutex::new(Pool {
                    idle: vec![slot],
                    live: 1,
                    restarts: 0,
                }),
                returned: Condvar::new(),
            }),
        })
    }

    pub fn registration(&self) -> &Arc<DocumentFormatRegistration> {
        &self.inner.registration
    }

    /// The file's bytes, as given to [`Self::open`].
    pub fn bytes(&self) -> &Arc<Vec<u8>> {
        &self.inner.bytes
    }

    /// Page sizes and title, checked: at least one page, every size positive and finite.
    pub fn info(&self) -> &DocumentInfo {
        &self.inner.info
    }

    pub fn page_count(&self) -> u32 {
        self.inner.info.pages.len() as u32
    }

    /// Draws page `page` (from 0) at `width` by `height` pixels.
    pub fn render_page(
        &self,
        page: u32,
        width: u32,
        height: u32,
    ) -> Result<PageImage, DocumentFormatError> {
        if page >= self.page_count() {
            return Err(DocumentFormatError::Invalid(format!(
                "there is no page {}",
                page + 1
            )));
        }
        let width = width.clamp(1, MAX_RENDER_SIDE);
        let height = height.clamp(1, MAX_RENDER_SIDE);
        if width as u64 * height as u64 > MAX_RENDER_PIXELS {
            return Err(DocumentFormatError::Failed(
                "the page image would be too large".to_owned(),
            ));
        }
        let img: PageImage = self.with_slot("render-page", |slot, engine| {
            let f = slot.render_page;
            slot.call(engine, f, CALL_DEADLINE, (page, width, height))
        })?;
        let ok = img.width > 0
            && img.height > 0
            && img.width <= MAX_RENDER_SIDE
            && img.height <= MAX_RENDER_SIDE
            && img.rgba.len() as u64 == img.width as u64 * img.height as u64 * 4;
        if !ok {
            log::warn!(
                "document formats: {} returned a malformed page image ({}x{}, {} bytes)",
                self.inner.registration.plugin_id,
                img.width,
                img.height,
                img.rgba.len()
            );
            return Err(DocumentFormatError::Failed(
                "it returned a malformed page image".to_owned(),
            ));
        }
        Ok(img)
    }

    /// The words of the given pages (from 0), in reading order. Pages without a text layer come
    /// back with no words; pages out of range are left out.
    pub fn page_words(&self, pages: &[u32]) -> Result<Vec<PageText>, DocumentFormatError> {
        let wanted = self.pages_in_range(pages);
        let mut out = Vec::with_capacity(wanted.len());
        for chunk in wanted.chunks(PAGES_PER_CALL) {
            let got: Vec<PageText> = self.with_slot("page-words", |slot, engine| {
                let f = slot.page_words;
                slot.call(engine, f, CALL_DEADLINE, (chunk,))
            })?;
            let mut by_page: HashMap<u32, Vec<Word>> = HashMap::new();
            for pt in got {
                if chunk.contains(&pt.page) {
                    by_page.entry(pt.page).or_default().extend(pt.words);
                }
            }
            for &page in chunk {
                let words = clean_words(by_page.remove(&page).unwrap_or_default());
                out.push(PageText { page, words });
            }
        }
        Ok(out)
    }

    /// The document's table of contents, checked (titles present, pages in range, levels from 0).
    pub fn outline(&self) -> Result<Vec<OutlineEntry>, DocumentFormatError> {
        let got: Vec<OutlineEntry> = self.with_slot("outline", |slot, engine| {
            let f = slot.outline;
            slot.call(engine, f, CALL_DEADLINE, ())
        })?;
        let pages = self.page_count();
        let mut out = Vec::new();
        for mut e in got.into_iter().take(MAX_OUTLINE_ENTRIES) {
            let title = clean_title(&e.title);
            if title.is_empty() || e.page >= pages {
                continue;
            }
            e.title = title;
            e.level = e.level.min(MAX_OUTLINE_LEVEL);
            e.y = e.y.and_then(clean_fraction);
            out.push(e);
        }
        Ok(out)
    }

    /// The link areas on the given pages (from 0). Links to pages out of range are left out.
    pub fn page_links(&self, pages: &[u32]) -> Result<Vec<Link>, DocumentFormatError> {
        let wanted = self.pages_in_range(pages);
        let count = self.page_count();
        let mut out = Vec::new();
        for chunk in wanted.chunks(PAGES_PER_CALL) {
            let got: Vec<Link> = self.with_slot("page-links", |slot, engine| {
                let f = slot.page_links;
                slot.call(engine, f, CALL_DEADLINE, (chunk,))
            })?;
            let mut per_page: HashMap<u32, usize> = HashMap::new();
            for mut link in got {
                if !chunk.contains(&link.page) {
                    continue;
                }
                let n = per_page.entry(link.page).or_default();
                if *n >= MAX_LINKS_PER_PAGE {
                    continue;
                }
                let Some((x, y, w, h)) = clean_box(link.x, link.y, link.width, link.height) else {
                    continue;
                };
                (link.x, link.y, link.width, link.height) = (x, y, w, h);
                match &mut link.target {
                    LinkTarget::Uri(uri) => {
                        let trimmed = uri.trim();
                        if trimmed.is_empty() || trimmed.chars().count() > MAX_URI_CHARS {
                            continue;
                        }
                        *uri = trimmed.to_owned();
                    }
                    LinkTarget::Page(target) => {
                        if target.page >= count {
                            continue;
                        }
                        target.y = target.y.and_then(clean_fraction);
                    }
                }
                *n += 1;
                out.push(link);
            }
        }
        Ok(out)
    }

    fn pages_in_range(&self, pages: &[u32]) -> Vec<u32> {
        let count = self.page_count();
        let mut wanted: Vec<u32> = pages.iter().copied().filter(|&p| p < count).collect();
        wanted.sort_unstable();
        wanted.dedup();
        wanted
    }

    /// Runs `f` on an idle instance, making one if there is none and the document may have
    /// another; otherwise waits for one to come back.
    fn with_slot<T>(
        &self,
        what: &str,
        f: impl FnOnce(&mut Slot, &FormatEngine) -> Result<T, CallFailure>,
    ) -> Result<T, DocumentFormatError> {
        let mut slot = self.take_slot()?;
        let result = f(&mut slot, &self.inner.engine);
        match result {
            Ok(v) => {
                self.give_back(slot);
                Ok(v)
            }
            Err(CallFailure::Answered(e)) => {
                self.give_back(slot);
                Err(e.into())
            }
            Err(CallFailure::Trapped(e)) => {
                drop(slot);
                {
                    let mut pool = lock(&self.inner.pool);
                    pool.live -= 1;
                    pool.restarts += 1;
                }
                self.inner.returned.notify_one();
                Err(describe_trap(&self.inner.registration.plugin_id, what, &e))
            }
        }
    }

    fn take_slot(&self) -> Result<Slot, DocumentFormatError> {
        let inner = &*self.inner;
        let mut pool = lock(&inner.pool);
        loop {
            if let Some(slot) = pool.idle.pop() {
                return Ok(slot);
            }
            let may_start = pool.restarts < MAX_RESTARTS;
            if may_start && pool.live < inner.max_instances {
                pool.live += 1;
                drop(pool);
                match self.start_slot() {
                    Ok(slot) => return Ok(slot),
                    Err(e) => {
                        lock(&inner.pool).live -= 1;
                        inner.returned.notify_one();
                        return Err(e);
                    }
                }
            }
            if pool.live == 0 {
                return Err(DocumentFormatError::Failed(
                    "it stopped after repeated errors; close and reopen the file to try again"
                        .to_owned(),
                ));
            }
            pool = inner.returned.wait(pool).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Makes another instance and opens the document in it.
    fn start_slot(&self) -> Result<Slot, DocumentFormatError> {
        let inner = &*self.inner;
        let mut slot = Slot::new(&inner.engine, &inner.component)?;
        let open = slot.open;
        let info: DocumentInfo = slot
            .call(
                &inner.engine,
                open,
                OPEN_DEADLINE,
                (inner.bytes.as_slice(),),
            )
            .map_err(|f| match f {
                CallFailure::Answered(e) => e.into(),
                CallFailure::Trapped(e) => describe_trap(&inner.registration.plugin_id, "open", &e),
            })?;
        if info.pages.len() != inner.info.pages.len() {
            return Err(DocumentFormatError::Failed(
                "it read the file differently the second time".to_owned(),
            ));
        }
        Ok(slot)
    }

    fn give_back(&self, slot: Slot) {
        lock(&self.inner.pool).idle.push(slot);
        self.inner.returned.notify_one();
    }
}

// ---- checks on what a plugin returns ----

fn clean_info(mut info: DocumentInfo) -> Result<DocumentInfo, DocumentFormatError> {
    if info.pages.is_empty() {
        return Err(DocumentFormatError::Invalid(
            "the file has no pages".to_owned(),
        ));
    }
    if info.pages.len() > MAX_PAGES {
        return Err(DocumentFormatError::Unsupported(format!(
            "it has more than {MAX_PAGES} pages"
        )));
    }
    for size in &mut info.pages {
        let fix = |v: f32| {
            if v.is_finite() && v > 0.0 {
                v.clamp(1.0, 20_000.0)
            } else {
                612.0
            }
        };
        size.width = fix(size.width);
        size.height = fix(size.height);
    }
    info.title = info
        .title
        .map(|t| clean_title(&t))
        .filter(|t| !t.is_empty());
    Ok(info)
}

fn clean_title(raw: &str) -> String {
    let visible: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let joined = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(MAX_TITLE_CHARS).collect()
}

fn clean_fraction(v: f32) -> Option<f32> {
    v.is_finite().then(|| v.clamp(0.0, 1.0))
}

/// Clamps a box to the page; `None` if it is not finite or ends up empty.
fn clean_box(x: f32, y: f32, w: f32, h: f32) -> Option<(f32, f32, f32, f32)> {
    if ![x, y, w, h].iter().all(|v| v.is_finite()) {
        return None;
    }
    let x0 = x.clamp(0.0, 1.0);
    let y0 = y.clamp(0.0, 1.0);
    let x1 = (x + w).clamp(0.0, 1.0);
    let y1 = (y + h).clamp(0.0, 1.0);
    (x1 > x0 && y1 > y0).then(|| (x0, y0, x1 - x0, y1 - y0))
}

fn clean_words(words: Vec<Word>) -> Vec<Word> {
    words
        .into_iter()
        .filter_map(|mut w| {
            let (x, y, width, height) = clean_box(w.x, w.y, w.width, w.height)?;
            let text: String = w
                .text
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_WORD_CHARS)
                .collect();
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            w.text = text.to_owned();
            (w.x, w.y, w.width, w.height) = (x, y, width, height);
            Some(w)
        })
        .take(MAX_WORDS_PER_PAGE)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_are_clamped_to_the_page() {
        let (x, y, w, h) = clean_box(-0.5, 0.2, 1.0, 0.1).unwrap();
        for (got, want) in [(x, 0.0), (y, 0.2), (w, 0.5), (h, 0.1)] {
            assert!((got - want).abs() < 1e-6, "{got} != {want}");
        }
        assert_eq!(clean_box(0.2, 0.2, -0.1, 0.1), None);
        assert_eq!(clean_box(f32::NAN, 0.0, 0.1, 0.1), None);
        assert_eq!(clean_box(1.2, 0.0, 0.1, 0.1), None);
    }

    #[test]
    fn info_is_repaired_or_refused() {
        let info = DocumentInfo {
            pages: vec![
                PageSize {
                    width: f32::NAN,
                    height: -3.0,
                },
                PageSize {
                    width: 500.0,
                    height: 700.0,
                },
            ],
            title: Some("  A\n title \u{7}".to_owned()),
        };
        let info = clean_info(info).unwrap();
        assert_eq!(
            info.pages[0],
            PageSize {
                width: 612.0,
                height: 612.0
            }
        );
        assert_eq!(info.title.as_deref(), Some("A title"));
        assert!(
            clean_info(DocumentInfo {
                pages: vec![],
                title: None
            })
            .is_err()
        );
    }

    #[test]
    fn instance_memory_limit_is_1_gib() {
        assert_eq!(INSTANCE_MEMORY_LIMIT_BYTES, 1 << 30);
    }

    #[test]
    fn opens_renders_and_queries_mock_document_format_plugin() {
        use super::super::mock_component::{
            MOCK_PLUGIN_NAME, build_mock_document_format_component, mock_document_bytes,
            mock_manifest,
        };

        let manifest = mock_manifest();
        let config = super::super::DocumentFormatManifestConfig::parse_from_manifest(&manifest)
            .unwrap()
            .unwrap();
        let id = manifest["id"].as_str().unwrap().to_owned();
        let tmp = std::env::temp_dir().join(format!(
            "zn-format-mock-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let wasm_path = tmp.join("plugin.wasm");
        std::fs::write(
            &wasm_path,
            build_mock_document_format_component().expect("encode mock component"),
        )
        .unwrap();

        let reg = Arc::new(DocumentFormatRegistration {
            cwasm_path: super::super::format_cwasm_path(&tmp, &id),
            plugin_id: id,
            plugin_name: MOCK_PLUGIN_NAME.into(),
            config,
            wasm_path,
        });

        let sample = mock_document_bytes(3);
        let session = DocumentSession::open(reg.clone(), Arc::new(sample)).expect("open");
        assert_eq!(session.page_count(), 3);
        assert_eq!(session.info().title.as_deref(), Some("Mock Document"));
        assert_eq!(
            session.info().pages[0],
            PageSize {
                width: 612.0,
                height: 792.0
            }
        );

        let img = session.render_page(0, 306, 396).expect("render");
        assert_eq!(
            (img.width, img.height, img.rgba.len()),
            (306, 396, 306 * 396 * 4)
        );
        assert_eq!(&img.rgba[..4], &[255, 255, 255, 255]);
        let ink = (45 * 306 + 45) * 4;
        assert!(img.rgba[ink] < 128, "the ink band should be drawn");

        let text = session.page_words(&[1, 0, 7, 0]).expect("words");
        assert_eq!(text.iter().map(|t| t.page).collect::<Vec<_>>(), vec![0, 1]);
        assert_eq!(text[0].words[0].text, "Zinc");
        assert!(text[1].words.iter().any(|w| w.text == "quokka"));

        let outline = session.outline().expect("outline");
        let rows: Vec<(&str, u32, u32)> = outline
            .iter()
            .map(|e| (e.title.as_str(), e.level, e.page))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("Introduction", 0, 0),
                ("Chapter two", 0, 1),
                ("Section 2.1", 1, 2)
            ]
        );

        let links = session.page_links(&[0, 1]).expect("links");
        assert_eq!(links.len(), 2);
        assert_eq!(
            links[0].target,
            LinkTarget::Uri("https://example.org/".into())
        );
        assert!(matches!(
            links[1].target,
            LinkTarget::Page(PageTarget { page: 1, .. })
        ));

        // Two threads at once: hold the first slot so the worker deterministically
        // spawns a second pooled instance instead of racing a fast mock render.
        let held = session.take_slot().expect("take first slot");
        let other = session.clone();
        let worker = thread::spawn(move || other.render_page(1, 200, 259).map(|i| i.width));
        assert_eq!(worker.join().unwrap().expect("render in thread"), 200);
        session.give_back(held);
        assert_eq!(session.render_page(2, 120, 155).expect("render").width, 120);
        assert_eq!(lock(&session.inner.pool).live, 2);

        // Out-of-range page and invalid magic rejection.
        assert!(matches!(
            session.render_page(9, 10, 10),
            Err(DocumentFormatError::Invalid(_))
        ));
        let broken = DocumentSession::open(reg.clone(), Arc::new(b"BADMAGIC\x01".to_vec()));
        assert!(
            matches!(broken, Err(DocumentFormatError::Invalid(_))),
            "{broken:?}"
        );
        let zero_pages = DocumentSession::open(reg.clone(), Arc::new(mock_document_bytes(0)));
        assert!(
            matches!(zero_pages, Err(DocumentFormatError::Invalid(_))),
            "{zero_pages:?}"
        );

        // File size cap enforcement.
        let mut small = (*reg).clone();
        small.config.max_file_bytes = 10;
        let too_big = DocumentSession::open(Arc::new(small), session.bytes().clone());
        assert!(matches!(too_big, Err(DocumentFormatError::TooLarge { .. })));

        assert!(reg.cwasm_path.is_file(), "the compiled plugin is cached");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn words_without_text_or_area_are_dropped() {
        let w = |text: &str, x: f32| Word {
            text: text.into(),
            x,
            y: 0.1,
            width: 0.1,
            height: 0.05,
            line: 0,
        };
        let kept = clean_words(vec![w(" hi ", 0.1), w("  ", 0.2), w("x", 2.0)]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "hi");
    }
}
