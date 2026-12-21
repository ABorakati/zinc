// MV3-compliant external ES module bootstrap for Zinc GPUI WebAssembly.
// Initializes @sqlite.org/sqlite-wasm with IndexedDB persistence (standalone web mode),
// wires globalThis.js_sql_* for Rust's JsSqlBackend, optionally connects the Chrome/Edge
// extension bridge (`CONTRACT.md`), synchronizes canvas viewport geometry with `gpui_web`,
// and launches zn_gpui_web.

import sqlite3InitModule from "./sqlite/index.mjs";
import init, * as znWasm from "./pkg/zn_gpui_web.js";

const IDB_NAME = "zinc-web-storage";
const IDB_VERSION = 1;
const IDB_STORE = "databases";
const IDB_KEY = "main";
const PERSIST_DEBOUNCE_MS = 250;
// A failed save (storage full or blocked) is tried again after this long.
const PERSIST_RETRY_MS = 10000;
// Held by the one tab that may write the stored library.
const STORAGE_LOCK = "zinc-web-storage";
const BRIDGE_REFRESH_DEBOUNCE_MS = 250;
// A tab refocus re-checks the library snapshot at most this often (an unchanged snapshot is a cheap 304).
const VISIBILITY_REFRESH_MIN_INTERVAL_MS = 5000;
const DEFAULT_DESKTOP_PORT = 23120;
// Compiled `sqlite3_stmt`s kept per bootstrap for repeated list/filter/inspector queries.
const STMT_CACHE_MAX = 64;

const MUTATING_SQL_RE =
  /^\s*(?:INSERT|UPDATE|DELETE|REPLACE|CREATE|ALTER|DROP|VACUUM|COMMIT|RELEASE|REINDEX|ANALYZE)\b/i;

function isExtensionOrigin() {
  const proto = String(window.location?.protocol || "").toLowerCase();
  return (
    proto === "chrome-extension:" ||
    proto === "moz-extension:" ||
    proto === "safari-web-extension:"
  );
}

function setLoadingStatus(text) {
  const status = document.getElementById("loading-status");
  if (status) {
    status.textContent = text;
  }
}

async function gunzipIfNeeded(bytes, contentType = "") {
  if (!(bytes instanceof Uint8Array) || bytes.byteLength < 2) {
    return bytes;
  }
  const isGzipMagic = bytes[0] === 0x1f && bytes[1] === 0x8b;
  if (!isGzipMagic && !String(contentType).toLowerCase().includes("gzip")) {
    return bytes;
  }
  if (typeof DecompressionStream === "undefined") {
    throw new Error("DecompressionStream('gzip') is unavailable in this browser");
  }
  const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

function setLoadingHidden() {
  const el = document.getElementById("loading");
  if (el) {
    el.classList.add("hidden");
  }
}

function showStartupError(err) {
  const status = document.getElementById("loading-status");
  if (status) {
    status.textContent = "Unable to start Zinc.";
  }
  const loading = document.getElementById("loading");
  if (loading) {
    let errEl = document.getElementById("loading-error");
    if (!errEl) {
      errEl = document.createElement("pre");
      errEl.id = "loading-error";
      loading.appendChild(errEl);
    }
    errEl.textContent = err instanceof Error ? err.message : String(err);
  }
  console.error("[zinc] startup failed:", err);
}

// ---------------------------------------------------------------------------
// IndexedDB SQLite persistence (a failed save is reported and tried again)
// ---------------------------------------------------------------------------

// Each tab keeps the whole database in memory and writes it back under one key, so a second writer would erase
// the first one's changes. Resolves true when this tab holds the lock, which it keeps until the page goes away.
// Browsers without Web Locks (and plain-http pages) cannot tell, and keep saving.
function claimStorage() {
  const locks = globalThis.navigator?.locks;
  if (!locks?.request) return Promise.resolve(true);
  return new Promise((resolve) => {
    locks
      .request(STORAGE_LOCK, { ifAvailable: true }, (lock) => {
        resolve(Boolean(lock));
        return lock ? new Promise(() => {}) : undefined;
      })
      .catch(() => resolve(true));
  });
}

function openPersistenceDb() {
  return new Promise((resolve) => {
    try {
      if (typeof globalThis.indexedDB === "undefined") {
        resolve(null);
        return;
      }
      const req = globalThis.indexedDB.open(IDB_NAME, IDB_VERSION);
      req.onupgradeneeded = () => {
        try {
          const idb = req.result;
          if (!idb.objectStoreNames.contains(IDB_STORE)) {
            idb.createObjectStore(IDB_STORE);
          }
        } catch {
          // Ignore upgrade errors; caller handles null fallback.
        }
      };
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => resolve(null);
      req.onblocked = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

async function idbLoadBytes(key = IDB_KEY) {
  const idb = await openPersistenceDb();
  if (!idb) return null;
  return new Promise((resolve) => {
    let settled = false;
    const finish = (value) => {
      if (settled) return;
      settled = true;
      try {
        idb.close();
      } catch {
        // Ignore close errors.
      }
      resolve(value);
    };
    try {
      const tx = idb.transaction(IDB_STORE, "readonly");
      const req = tx.objectStore(IDB_STORE).get(key);
      req.onsuccess = () => {
        const val = req.result;
        if (val instanceof Uint8Array) {
          finish(val);
        } else if (val instanceof ArrayBuffer) {
          finish(new Uint8Array(val));
        } else if (ArrayBuffer.isView(val)) {
          finish(new Uint8Array(val.buffer, val.byteOffset, val.byteLength));
        } else {
          finish(null);
        }
      };
      req.onerror = () => finish(null);
      tx.onabort = () => finish(null);
    } catch {
      finish(null);
    }
  });
}

async function idbSaveBytes(bytes, key = IDB_KEY) {
  if (!(bytes instanceof Uint8Array) || bytes.byteLength === 0) {
    return false;
  }
  const idb = await openPersistenceDb();
  if (!idb) return false;
  return new Promise((resolve) => {
    let settled = false;
    const finish = (ok) => {
      if (settled) return;
      settled = true;
      try {
        idb.close();
      } catch {
        // Ignore close errors.
      }
      resolve(ok);
    };
    try {
      const tx = idb.transaction(IDB_STORE, "readwrite");
      tx.objectStore(IDB_STORE).put(bytes, key);
      tx.oncomplete = () => finish(true);
      tx.onerror = () => finish(false);
      tx.onabort = () => finish(false);
    } catch {
      finish(false);
    }
  });
}

async function idbDeleteBytes(key = IDB_KEY) {
  const idb = await openPersistenceDb();
  if (!idb) return false;
  return new Promise((resolve) => {
    let settled = false;
    const finish = (ok) => {
      if (settled) return;
      settled = true;
      try {
        idb.close();
      } catch {
        // Ignore close errors.
      }
      resolve(ok);
    };
    try {
      const tx = idb.transaction(IDB_STORE, "readwrite");
      tx.objectStore(IDB_STORE).delete(key);
      tx.oncomplete = () => finish(true);
      tx.onerror = () => finish(false);
      tx.onabort = () => finish(false);
    } catch {
      finish(false);
    }
  });
}

function serializeMainDb(sqlite3, db) {
  // Prefer sqlite3_js_db_export (official wrapper around sqlite3_serialize that manages
  // 8-byte aligned pSize + sqlite3_free safely), falling back to direct sqlite3_serialize.
  if (typeof sqlite3.capi.sqlite3_js_db_export === "function") {
    return sqlite3.capi.sqlite3_js_db_export(db.pointer, "main");
  }
  if (typeof sqlite3.capi.sqlite3_serialize === "function") {
    const scope = sqlite3.wasm.scopedAllocPush();
    let ptr = 0;
    try {
      const pSize = sqlite3.wasm.scopedAlloc(8);
      ptr = sqlite3.capi.sqlite3_serialize(db.pointer, "main", pSize, 0);
      if (!ptr) return new Uint8Array();
      const size = Number(sqlite3.wasm.peek(pSize, "i64"));
      return size > 0 ? sqlite3.wasm.heap8u().slice(ptr, ptr + size) : new Uint8Array();
    } finally {
      if (ptr) sqlite3.capi.sqlite3_free(ptr);
      sqlite3.wasm.scopedAllocPop(scope);
    }
  }
  return new Uint8Array();
}

function deserializeMainDb(sqlite3, db, bytes) {
  if (!(bytes instanceof Uint8Array) || bytes.byteLength < 100) {
    return false;
  }
  // Verify SQLite 3 file magic header ("SQLite")
  if (
    bytes[0] !== 0x53 ||
    bytes[1] !== 0x51 ||
    bytes[2] !== 0x4c ||
    bytes[3] !== 0x69 ||
    bytes[4] !== 0x74 ||
    bytes[5] !== 0x65
  ) {
    return false;
  }
  // WAL-mode databases (header bytes 18-19 === 2) cannot be deserialized into :memory:.
  // `bytes` is a freshly fetched or loaded buffer that the caller does not reuse, so patch it in
  // place instead of copying the whole snapshot (tens of MiB) first.
  if (bytes[18] === 2) bytes[18] = 1;
  if (bytes[19] === 2) bytes[19] = 1;

  const p = sqlite3.wasm.allocFromTypedArray(bytes);
  const flags =
    sqlite3.capi.SQLITE_DESERIALIZE_FREEONCLOSE |
    sqlite3.capi.SQLITE_DESERIALIZE_RESIZEABLE;
  const rc = sqlite3.capi.sqlite3_deserialize(
    db.pointer,
    "main",
    p,
    bytes.byteLength,
    bytes.byteLength,
    flags,
  );
  if (rc !== 0) {
    try {
      sqlite3.wasm.dealloc(p);
    } catch {
      // Ignore cleanup errors.
    }
    return false;
  }
  return true;
}

function isMutatingSql(sql) {
  if (typeof sql !== "string" || sql.length === 0) return false;
  return MUTATING_SQL_RE.test(sql);
}

// ---------------------------------------------------------------------------
// SQLite WASM <-> Rust JsSqlBackend bridge
// ---------------------------------------------------------------------------

function encodeSqlCell(value) {
  if (value === null || value === undefined) {
    return null;
  }
  if (value instanceof Uint8Array) {
    return { __blob__: Array.from(value) };
  }
  if (typeof value === "bigint") {
    return Number(value);
  }
  return value;
}

// The snapshot (source + ETag) currently loaded into the main DB, or null when unknown or when
// the main DB was modified locally since. Lets a refresh send If-None-Match and skip an unchanged 24 MiB download.
let loadedSnapshot = null;

function snapshotEtagFor(source) {
  return loadedSnapshot && loadedSnapshot.source === source ? loadedSnapshot.etag : null;
}

function bindSqlParams(stmt, paramsJson) {
  if (!paramsJson || paramsJson === "[]") {
    return;
  }
  const params = JSON.parse(paramsJson);
  if (!Array.isArray(params) || params.length === 0) {
    return;
  }
  for (let i = 0; i < params.length; i++) {
    const val = params[i];
    if (val === null || val === undefined) {
      stmt.bind(i + 1, null);
    } else if (Array.isArray(val)) {
      stmt.bind(i + 1, new Uint8Array(val));
    } else if (typeof val === "boolean") {
      stmt.bind(i + 1, val ? 1 : 0);
    } else {
      stmt.bind(i + 1, val);
    }
  }
}

async function setupSqliteBridge(opts = {}) {
  const skipIdbLoad = Boolean(opts.skipIdbLoad);
  // The extension's library tab never stores its copy, so it does not compete for the stored library.
  const ownsStorage = !skipIdbLoad && (await claimStorage());
  // Read by the Rust app at startup: a tab that does not own the stored library opens it read-only.
  globalThis.js_library_owned_elsewhere = () => !skipIdbLoad && !ownsStorage;
  const params = new URLSearchParams(window.location.search);
  const resetParam = params.get("reset");
  let shouldReset = false;

  if (resetParam === "1" || resetParam === "true") {
    if (ownsStorage) {
      // A link can carry ?reset=1: never delete a stored library without asking.
      shouldReset =
        !(await idbLoadBytes(IDB_KEY)) ||
        window.confirm("Delete the library stored in this browser? This cannot be undone.");
      if (shouldReset) await idbDeleteBytes(IDB_KEY);
    }
    try {
      params.delete("reset");
      const nextSearch = params.toString();
      const nextUrl = `${window.location.pathname}${nextSearch ? `?${nextSearch}` : ""}${window.location.hash}`;
      window.history.replaceState(null, "", nextUrl);
    } catch {
      // Non-fatal in sandboxed or extension origins.
    }
  }

  const sqlite3 = await sqlite3InitModule({
    locateFile: (file) => new URL(`./sqlite/${file}`, import.meta.url).href,
  });

  const db = new sqlite3.oo1.DB(":memory:", "c");
  const handles = new Map([[1, db]]);

  let restoredFromIdb = false;
  if (!shouldReset && !skipIdbLoad) {
    try {
      const saved = await idbLoadBytes(IDB_KEY);
      if (saved && saved.byteLength > 0) {
        restoredFromIdb = deserializeMainDb(sqlite3, db, saved);
      }
    } catch {
      restoredFromIdb = false;
    }
  }

  let persistEnabled = ownsStorage;
  let persistTimer = null;
  let persistDirty = false;
  let persistInFlight = false;
  let saveFailureShown = false;

  const setPersistEnabled = (enabled) => {
    persistEnabled = Boolean(enabled);
    if (!persistEnabled) {
      persistDirty = false;
      if (persistTimer !== null) {
        clearTimeout(persistTimer);
        persistTimer = null;
      }
    }
  };

  // Bounded LRU of prepared statements (Map keeps insertion order: first key = least recently used).
  // Keyed by handle + SQL. Every cached statement is reset after use, so it never holds a read lock.
  const stmtCache = new Map();

  const clearStmtCache = () => {
    for (const entry of stmtCache.values()) {
      try {
        entry.stmt.finalize();
      } catch {
        // Statement already finalized with its connection.
      }
    }
    stmtCache.clear();
  };

  const evictStmt = (key, entry) => {
    stmtCache.delete(key);
    try {
      entry.stmt.finalize();
    } catch {
      // Ignore finalize errors.
    }
  };

  const acquireStmt = (handle, conn, sql) => {
    const key = `${handle}\u0000${sql}`;
    let entry = stmtCache.get(key);
    if (entry) {
      stmtCache.delete(key);
      stmtCache.set(key, entry);
      return { key, entry };
    }
    const stmt = conn.prepare(sql);
    entry = { stmt, colNames: stmt.columnCount > 0 ? stmt.getColumnNames() : [] };
    stmtCache.set(key, entry);
    if (stmtCache.size > STMT_CACHE_MAX) {
      const oldestKey = stmtCache.keys().next().value;
      evictStmt(oldestKey, stmtCache.get(oldestKey));
    }
    return { key, entry };
  };

  // Run `fn(entry)` with a reset, binding-free cached statement; drop it from the cache on any error.
  const withCachedStmt = (handle, sql, fn) => {
    const conn = getDb(handle);
    const { key, entry } = acquireStmt(handle, conn, sql);
    try {
      entry.stmt.reset(true);
      return fn(conn, entry);
    } catch (err) {
      evictStmt(key, entry);
      throw err;
    } finally {
      if (stmtCache.get(key) === entry) {
        try {
          entry.stmt.reset(true);
        } catch {
          evictStmt(key, entry);
        }
      }
    }
  };

  const replaceMainDb = (bytes) => {
    if (!(bytes instanceof Uint8Array) || bytes.byteLength < 100) {
      return false;
    }
    try {
      if (
        typeof sqlite3.capi.sqlite3_get_autocommit === "function" &&
        sqlite3.capi.sqlite3_get_autocommit(db.pointer) === 0
      ) {
        return false;
      }
    } catch {
      // Best-effort check.
    }
    // Compiled statements belong to the schema being replaced.
    clearStmtCache();
    const ok = deserializeMainDb(sqlite3, db, bytes);
    if (ok) {
      try {
        db.exec("PRAGMA foreign_keys = ON;");
      } catch {
        // Non-fatal.
      }
    }
    return ok;
  };

  const exportMainBytes = () => {
    try {
      return serializeMainDb(sqlite3, db);
    } catch {
      return new Uint8Array();
    }
  };

  const flushPersistence = async () => {
    if (!persistEnabled || !persistDirty || persistInFlight) {
      return false;
    }
    // Wait if SQLite is currently inside an explicit transaction.
    try {
      if (
        typeof sqlite3.capi.sqlite3_get_autocommit === "function" &&
        sqlite3.capi.sqlite3_get_autocommit(db.pointer) === 0
      ) {
        schedulePersist();
        return false;
      }
    } catch {
      // Proceed best-effort if autocommit check is unavailable.
    }

    persistDirty = false;
    persistInFlight = true;
    let saved = false;
    try {
      const snapshot = exportMainBytes();
      saved = snapshot.byteLength > 0 && (await idbSaveBytes(snapshot, IDB_KEY));
    } catch {
      saved = false;
    } finally {
      persistInFlight = false;
    }
    if (saved) {
      saveFailureShown = false;
      if (persistDirty) schedulePersist();
    } else if (persistEnabled) {
      // Still unsaved: keep it dirty, say so once, and try again.
      if (!saveFailureShown) {
        saveFailureShown = notifyWasmToast(
          "Your changes are not saved",
          "This browser could not store the library. Zinc keeps trying. Free up storage space and keep this tab open.",
          "error",
        );
      }
      schedulePersist(PERSIST_RETRY_MS);
    }
    return saved;
  };

  const schedulePersist = (delayMs = PERSIST_DEBOUNCE_MS) => {
    if (!persistEnabled) return;
    persistDirty = true;
    clearTimeout(persistTimer);
    persistTimer = setTimeout(() => {
      persistTimer = null;
      void flushPersistence();
    }, delayMs);
  };

  const flushOnHide = () => {
    if (persistDirty && persistEnabled) {
      if (persistTimer !== null) {
        clearTimeout(persistTimer);
        persistTimer = null;
      }
      void flushPersistence();
    }
  };
  window.addEventListener("pagehide", flushOnHide);
  // A save started while the page unloads may not finish, so ask before leaving with unsaved changes.
  window.addEventListener("beforeunload", (event) => {
    if (persistEnabled && (persistDirty || persistInFlight)) {
      event.preventDefault();
      event.returnValue = "";
      flushOnHide();
    }
  });
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") {
      flushOnHide();
    }
  });

  const resetDemoDb = async (opts = {}) => {
    if (!ownsStorage) return { ok: false, cleared: false };
    if (persistTimer !== null) {
      clearTimeout(persistTimer);
      persistTimer = null;
    }
    persistDirty = false;
    if (!opts?.keepSaving) {
      persistEnabled = false;
    }
    const cleared = await idbDeleteBytes(IDB_KEY);
    if (opts?.reload === true) {
      window.location.reload();
    }
    return { ok: true, cleared };
  };

  window.__zincResetDemoDb = resetDemoDb;
  window.__zincDb = {
    restoredFromIdb,
    source: restoredFromIdb ? "indexeddb" : "memory",
    hydratedBytes: 0,
    hydratedAt: null,
    exportBytes: exportMainBytes,
    flushPersistence,
    resetDemoDb,
    replaceMainDb,
    setPersistEnabled,
  };

  const getDb = (handle) => {
    const found = handles.get(handle);
    if (!found) {
      throw new Error(`Unknown SQLite handle: ${handle}`);
    }
    return found;
  };

  // Columnar result: column names once per query, then one value array per row:
  // `{"cols":["id","title"],"rows":[[1,"a"],[2,"b"]]}`.
  globalThis.js_sql_query = (handle, sql, paramsJson) =>
    withCachedStmt(handle, sql, (_conn, { stmt, colNames }) => {
      bindSqlParams(stmt, paramsJson);
      const n = colNames.length;
      const rows = [];
      while (stmt.step()) {
        const row = new Array(n);
        stmt.get(row);
        for (let i = 0; i < n; i++) {
          const v = row[i];
          if (v !== null && typeof v !== "number" && typeof v !== "string") {
            row[i] = encodeSqlCell(v);
          }
        }
        rows.push(row);
      }
      return JSON.stringify({ cols: colNames, rows });
    });

  globalThis.js_sql_exec = (handle, sql, paramsJson) =>
    withCachedStmt(handle, sql, (conn, { stmt }) => {
      bindSqlParams(stmt, paramsJson);
      stmt.step();
      const changed = conn.changes();
      if (handle === 1 && (changed > 0 || isMutatingSql(sql))) {
        loadedSnapshot = null;
        schedulePersist();
      }
      return changed;
    });

  globalThis.js_sql_exec_batch = (handle, sql) => {
    const conn = getDb(handle);
    conn.exec(sql);
    if (handle === 1 && (conn.changes() > 0 || isMutatingSql(sql))) {
      loadedSnapshot = null;
      schedulePersist();
    }
    return '{"ok":true}';
  };

  globalThis.js_sql_last_rowid = (handle) => {
    const conn = getDb(handle);
    return BigInt(sqlite3.capi.sqlite3_last_insert_rowid(conn.pointer));
  };

  return {
    sqlite3,
    db,
    restoredFromIdb,
    exportMainBytes,
    flushPersistence,
    replaceMainDb,
    setPersistEnabled,
  };
}

// ---------------------------------------------------------------------------
// Canvas viewport / DPR synchronization for gpui_web hit-testing accuracy
// ---------------------------------------------------------------------------

function installCanvasViewportSync() {
  let resyncScheduled = false;
  let lastNudgeAt = 0;

  const getCanvas = () => document.querySelector("canvas");

  const readViewportInfo = () => {
    const canvas = getCanvas();
    const dpr = window.devicePixelRatio || 1;
    if (!canvas) {
      return {
        cssWidth: window.innerWidth,
        cssHeight: window.innerHeight,
        backingWidth: 0,
        backingHeight: 0,
        dpr,
        scaleX: dpr,
        scaleY: dpr,
      };
    }
    const rect = canvas.getBoundingClientRect();
    return {
      cssWidth: rect.width,
      cssHeight: rect.height,
      backingWidth: canvas.width,
      backingHeight: canvas.height,
      dpr,
      scaleX: rect.width > 0 ? canvas.width / rect.width : dpr,
      scaleY: rect.height > 0 ? canvas.height / rect.height : dpr,
    };
  };

  window.__zincViewportInfo = readViewportInfo;

  // Ensure gpui_web's ResizeObserver (device-pixel-content-box) stays 1:1 with the CSS box
  // across viewport resizes, visualViewport changes, and DPR transitions (e.g. 1.25x Windows DPI
  // or simultaneous CSS+DPR changes where physical dimensions stay equal).
  let pendingForceNudge = false;

  const checkAndSyncCanvas = () => {
    resyncScheduled = false;
    const forceNudge = pendingForceNudge;
    pendingForceNudge = false;
    const canvas = getCanvas();
    if (!canvas) return;

    if (canvas.style.width !== "100%") {
      canvas.style.width = "100%";
    }
    if (canvas.style.height !== "100%") {
      canvas.style.height = "100%";
    }

    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;

    const dpr = window.devicePixelRatio || 1;
    const expectedW = Math.round(rect.width * dpr);
    const expectedH = Math.round(rect.height * dpr);
    const driftW = Math.abs(canvas.width - expectedW);
    const driftH = Math.abs(canvas.height - expectedH);

    const now = performance.now();
    if ((forceNudge || driftW > 2 || driftH > 2) && now - lastNudgeAt > 150) {
      lastNudgeAt = now;
      // Nudge CSS box by 1px for a single frame and restore immediately so gpui_web's
      // ResizeObserver re-measures devicePixelContentBoxSize with the current devicePixelRatio.
      canvas.style.height = `${Math.max(1, Math.round(rect.height) - 1)}px`;
      requestAnimationFrame(() => {
        canvas.style.width = "100%";
        canvas.style.height = "100%";
      });
    }
  };

  const scheduleCheck = (forceNudge = false) => {
    if (forceNudge) {
      pendingForceNudge = true;
    }
    if (resyncScheduled) return;
    resyncScheduled = true;
    requestAnimationFrame(() => {
      requestAnimationFrame(checkAndSyncCanvas);
    });
  };

  window.addEventListener("resize", () => scheduleCheck(false), { passive: true });
  if (window.visualViewport) {
    window.visualViewport.addEventListener("resize", () => scheduleCheck(false), { passive: true });
  }

  let dprMediaQuery = null;
  const watchDpr = () => {
    if (typeof window.matchMedia !== "function") return;
    const current = window.devicePixelRatio || 1;
    const next = window.matchMedia(`(resolution: ${current}dppx)`);
    const onDprChange = () => {
      scheduleCheck(true);
      watchDpr();
    };
    if (dprMediaQuery && dprMediaQuery.removeEventListener) {
      dprMediaQuery.removeEventListener("change", onDprChange);
    }
    dprMediaQuery = next;
    if (next.addEventListener) {
      next.addEventListener("change", onDprChange, { once: true });
    }
  };
  watchDpr();
  scheduleCheck();
}

// ---------------------------------------------------------------------------
// Optional Chrome/Edge Extension bridge (CONTRACT.md)
// ---------------------------------------------------------------------------

async function readConnectorSettings() {
  try {
    const storage = globalThis.chrome?.storage?.local;
    if (storage && typeof storage.get === "function") {
      const stored = await storage.get("zinc_connector_settings");
      const s = stored?.zinc_connector_settings;
      if (s && typeof s === "object") {
        const port = Number(s.desktopPort);
        const apiToken = typeof s.apiToken === "string" ? s.apiToken.trim() : "";
        return {
          mode: typeof s.mode === "string" ? s.mode : "auto",
          desktopPort:
            Number.isInteger(port) && port >= 1 && port <= 65535 ? port : DEFAULT_DESKTOP_PORT,
          apiToken,
        };
      }
    }
  } catch {
    // Fall back to defaults.
  }
  return { mode: "auto", desktopPort: DEFAULT_DESKTOP_PORT, apiToken: "" };
}

const DESKTOP_HTTP_SOURCE = "desktop-http";

async function fetchSnapshotFromDesktopHttp(desktopPort, signal, apiToken = "") {
  const etag = snapshotEtagFor(DESKTOP_HTTP_SOURCE);
  // `raw=1`: loopback needs no gzip, so skip compressing on the server and gunzipping here.
  const headers = {};
  if (etag) headers["If-None-Match"] = etag;
  if (apiToken) headers.Authorization = `Bearer ${apiToken}`;
  let res;
  try {
    res = await fetch(`http://127.0.0.1:${desktopPort}/api/browser/db?raw=1`, {
      method: "GET",
      cache: "no-store",
      headers,
      signal,
    });
  } catch (err) {
    // A server that does not allow If-None-Match in its CORS preflight fails the conditional
    // request outright: forget the ETag and retry once as a plain download.
    if (etag && !signal?.aborted) {
      loadedSnapshot = null;
      return fetchSnapshotFromDesktopHttp(desktopPort, signal, apiToken);
    }
    throw err;
  }
  if (res.status === 304 && etag) {
    return { notModified: true, source: DESKTOP_HTTP_SOURCE };
  }
  if (!res.ok) {
    throw new Error(`Desktop HTTP /api/browser/db returned HTTP ${res.status}`);
  }
  const raw = new Uint8Array(await res.arrayBuffer());
  const bytes = await gunzipIfNeeded(raw, res.headers.get("content-type") || "");
  return { bytes, source: DESKTOP_HTTP_SOURCE, etag: res.headers.get("etag") };
}

async function fetchBridgeDbSnapshot(bridge, { preferDesktopFirst = false, allowDesktopFallback = true, desktopPort = DEFAULT_DESKTOP_PORT, apiToken = "" } = {}) {
  const tryDesktop = async (timeoutMs) => {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), timeoutMs);
    try {
      return await fetchSnapshotFromDesktopHttp(desktopPort, controller.signal, apiToken);
    } finally {
      clearTimeout(timer);
    }
  };

  // If the native messaging host wasn't registered (so bridge fell back to browser OPFS),
  // still check Desktop HTTP first when not explicitly in browser-only mode so Open Library
  // matches the popup's 3-tier waterfall (Desktop HTTP -> Native Host -> Browser OPFS).
  if (preferDesktopFirst && allowDesktopFallback) {
    try {
      const desk = await tryDesktop(2000);
      if (desk?.notModified || desk?.bytes?.byteLength >= 100) {
        return desk;
      }
    } catch {
      // Desktop HTTP not reachable; proceed to bridge (Browser OPFS).
    }
  }

  let bridgeErr = null;
  if (bridge) {
    try {
      const source = `bridge-${bridge.mode || "unknown"}`;
      const etag = snapshotEtagFor(source);
      const res = await bridge.apiFetch("/api/browser/db", {
        headers: etag ? { "If-None-Match": etag } : {},
      });
      if (res.status === 304 && etag) {
        return { notModified: true, source };
      }
      if (res.ok) {
        const raw = new Uint8Array(await res.arrayBuffer());
        const bytes = await gunzipIfNeeded(raw, res.headers.get("content-type") || "");
        if (bytes.byteLength >= 100) {
          return { bytes, source, etag: res.headers.get("etag") };
        }
        bridgeErr = new Error("Empty SQLite snapshot from extension bridge");
      } else {
        bridgeErr = new Error(`Extension bridge /api/browser/db returned HTTP ${res.status}`);
      }
    } catch (err) {
      bridgeErr = err;
    }
  }

  if (allowDesktopFallback && !preferDesktopFirst) {
    try {
      return await tryDesktop(5000);
    } catch (desktopErr) {
      if (bridgeErr) {
        console.warn("[zinc] bridge snapshot failed:", bridgeErr, "| desktop fallback:", desktopErr);
      } else {
        console.warn("[zinc] desktop snapshot fetch failed:", desktopErr);
      }
      return null;
    }
  }

  if (bridgeErr) {
    console.warn("[zinc] browser library snapshot failed:", bridgeErr);
  }
  return null;
}

// Resolves to "replaced" (new snapshot loaded), "unchanged" (server answered 304: the loaded
// snapshot is current, nothing was touched) or "failed".
async function hydrateSqliteFromBridge(bridge, sqliteCtx, opts = {}) {
  const snap = await fetchBridgeDbSnapshot(bridge, opts);
  if (snap?.notModified) {
    return "unchanged";
  }
  if (!snap || !snap.bytes || snap.bytes.byteLength < 100) {
    return "failed";
  }
  const replaced = sqliteCtx.replaceMainDb(snap.bytes);
  loadedSnapshot = replaced && snap.etag ? { source: snap.source, etag: snap.etag } : null;
  if (replaced) {
    sqliteCtx.setPersistEnabled(false);
    if (window.__zincDb) {
      window.__zincDb.source = snap.source;
      window.__zincDb.hydratedBytes = snap.bytes.byteLength;
      window.__zincDb.hydratedAt = Date.now();
    }
  }
  return replaced ? "replaced" : "failed";
}

async function maybeInitExtensionBridge(sqliteCtx) {
  const params = new URLSearchParams(window.location.search);
  const queryBrowserMode = params.get("mode") === "browser";
  const hasChromeRuntime =
    typeof globalThis.chrome !== "undefined" && Boolean(globalThis.chrome?.runtime?.id);

  if (!queryBrowserMode && !hasChromeRuntime) {
    window.__ZINC_EXTENSION_BRIDGE__ = null;
    return null;
  }

  const extSettings = await readConnectorSettings();
  const isBrowserMode = queryBrowserMode || extSettings.mode === "browser";

  let bridge = null;
  try {
    const { initExtensionBridge } = await import("./extension-bridge.js");
    bridge = await initExtensionBridge({
      mode: isBrowserMode ? "browser" : undefined,
      serializeDb: sqliteCtx?.exportMainBytes,
      flushPersistence: sqliteCtx?.flushPersistence,
    });
  } catch (err) {
    console.warn("[zinc] extension bridge initialization failed:", err);
    window.__ZINC_EXTENSION_BRIDGE__ = null;
  }

  const allowDesktopFallback = !isBrowserMode && extSettings.mode !== "native";
  const preferDesktopFirst =
    allowDesktopFallback && (!bridge || bridge.mode === "browser" || extSettings.mode === "desktop");
  const snapOpts = {
    preferDesktopFirst,
    allowDesktopFallback,
    desktopPort: extSettings.desktopPort,
    apiToken: extSettings.apiToken,
  };

  setLoadingStatus("Loading your Zinc library…");
  await hydrateSqliteFromBridge(bridge, sqliteCtx, snapOpts);

  if (bridge) {
    // Keep bridge state metadata fresh in the background without blocking first paint.
    void bridge.syncFromBridge();
  }

  return { bridge, snapOpts };
}

function wireLiveBridgeRefresh(bridgeCtx, sqliteCtx) {
  if (!bridgeCtx) return;
  const { bridge, snapOpts } = bridgeCtx;
  let refreshTimer = null;
  let refreshInFlight = false;
  let refreshQueued = false;
  // The initial hydrate just ran, so a refocus right after boot has nothing new to fetch.
  let lastRefreshAt = Date.now();

  const runRefresh = async () => {
    if (refreshInFlight) {
      refreshQueued = true;
      return;
    }
    refreshInFlight = true;
    try {
      // "unchanged" (304): the database and the rendered UI are already current.
      const result = await hydrateSqliteFromBridge(bridge, sqliteCtx, snapOpts);
      if (result === "replaced" && typeof znWasm.zinc_notify_db_changed === "function") {
        znWasm.zinc_notify_db_changed();
      }
      if (bridge) {
        void bridge.syncFromBridge();
      }
    } catch (err) {
      console.warn("[zinc] live library refresh failed:", err);
    } finally {
      refreshInFlight = false;
      lastRefreshAt = Date.now();
      if (refreshQueued) {
        refreshQueued = false;
        scheduleRefresh();
      }
    }
  };

  const scheduleRefresh = () => {
    if (refreshTimer !== null) {
      clearTimeout(refreshTimer);
    }
    refreshTimer = setTimeout(() => {
      refreshTimer = null;
      void runRefresh();
    }, BRIDGE_REFRESH_DEBOUNCE_MS);
  };

  if (bridge && typeof bridge.onChanged === "function") {
    bridge.onChanged(() => {
      scheduleRefresh();
    });
  }

  // Also refresh when the user switches back to the Library tab after saving from another tab.
  // Deduped: skip while a refresh is running or pending, and when one finished moments ago.
  // The refresh is conditional (If-None-Match), so an unchanged library costs a 304, not a download.
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState !== "visible") return;
    if (refreshInFlight || refreshTimer !== null) return;
    if (Date.now() - lastRefreshAt < VISIBILITY_REFRESH_MIN_INTERVAL_MS) return;
    scheduleRefresh();
  });

  if (window.__zincDb) {
    window.__zincDb.refreshFromBridge = runRefresh;
  }
}

// ---------------------------------------------------------------------------
// Live item & PDF reveal bridge (extension message, query & hashchange -> WASM)
// ---------------------------------------------------------------------------

let wasmReady = false;
let pendingReveal = null;
let activeBridgeCtx = null;
let triggerBridgeRefresh = null;

function parseRevealFromParams(raw) {
  if (typeof raw !== "string" || raw.length === 0) {
    return null;
  }
  const clean = raw.startsWith("?") || raw.startsWith("#") ? raw.slice(1) : raw;
  if (!clean) return null;
  const params = new URLSearchParams(clean);
  const itemKey = (params.get("item") || "").trim();
  if (!itemKey) return null;
  const attachmentKey = (params.get("attachment") || params.get("openAttachment") || "").trim() || null;
  return { itemKey, attachmentKey };
}

function queryAttachmentInfoFromSqlite(itemKey, explicitAttachmentKey) {
  if (typeof globalThis.js_sql_query !== "function") {
    return null;
  }
  try {
    if (explicitAttachmentKey) {
      const raw = globalThis.js_sql_query(
        1,
        "SELECT item_key, path, content_type FROM attachments WHERE item_key = ? LIMIT 1",
        JSON.stringify([explicitAttachmentKey]),
      );
      const parsed = JSON.parse(raw);
      const row = parsed?.rows?.[0];
      if (row) {
        return {
          key: String(row[0] || explicitAttachmentKey),
          path: typeof row[1] === "string" ? row[1] : "",
          contentType: typeof row[2] === "string" ? row[2] : "",
        };
      }
      return { key: explicitAttachmentKey, path: "", contentType: "application/pdf" };
    }
    const raw = globalThis.js_sql_query(
      1,
      "SELECT a.item_key, a.path, a.content_type FROM items i JOIN attachments a ON a.item_key = i.key WHERE i.parent_key = ? AND i.deleted = 0 AND lower(coalesce(a.content_type, '')) LIKE '%pdf%' ORDER BY a.item_key LIMIT 1",
      JSON.stringify([itemKey]),
    );
    const parsed = JSON.parse(raw);
    const row = parsed?.rows?.[0];
    if (row) {
      return {
        key: String(row[0] || ""),
        path: typeof row[1] === "string" ? row[1] : "",
        contentType: typeof row[2] === "string" ? row[2] : "",
      };
    }
  } catch (err) {
    console.warn("[zinc] attachment SQLite lookup failed:", err);
  }
  return null;
}

async function fetchAttachmentBytesFromBridge(bridgeCtx, attachmentKey) {
  if (!attachmentKey || !bridgeCtx) return null;
  const { bridge, snapOpts } = bridgeCtx;
  const path = `/api/attachments/${encodeURIComponent(attachmentKey)}/file`;

  const tryDesktop = async () => {
    const port = snapOpts?.desktopPort || DEFAULT_DESKTOP_PORT;
    const res = await fetch(`http://127.0.0.1:${port}${path}`, { cache: "no-store" });
    if (!res.ok) return null;
    const bytes = new Uint8Array(await res.arrayBuffer());
    return bytes.byteLength > 0 ? bytes : null;
  };

  const tryBridge = async () => {
    if (!bridge || typeof bridge.apiFetch !== "function") return null;
    const res = await bridge.apiFetch(path);
    if (!res.ok) return null;
    const bytes = new Uint8Array(await res.arrayBuffer());
    return bytes.byteLength > 0 ? bytes : null;
  };

  try {
    if (snapOpts?.preferDesktopFirst && snapOpts?.allowDesktopFallback) {
      const desk = await tryDesktop().catch(() => null);
      if (desk) return desk;
      return await tryBridge().catch(() => null);
    }
    const viaBridge = await tryBridge().catch(() => null);
    if (viaBridge) return viaBridge;
    if (snapOpts?.allowDesktopFallback) {
      return await tryDesktop().catch(() => null);
    }
  } catch {
    // Non-fatal: item still reveals in the list even if PDF bytes could not be loaded.
  }
  return null;
}

async function preloadAttachmentPdfIntoWasm(itemKey, explicitAttachmentKey) {
  if (!wasmReady || typeof znWasm.zinc_register_memory_pdf !== "function") {
    return explicitAttachmentKey || null;
  }
  const info = queryAttachmentInfoFromSqlite(itemKey, explicitAttachmentKey);
  const attKey = explicitAttachmentKey || info?.key || null;
  if (!attKey) return null;
  const bytes = await fetchAttachmentBytesFromBridge(activeBridgeCtx, attKey);
  if (bytes && bytes.byteLength > 0) {
    if (info?.path) {
      znWasm.zinc_register_memory_pdf(info.path, bytes);
    }
    znWasm.zinc_register_memory_pdf(attKey, bytes);
  }
  return attKey;
}

function deliverRevealItem(key, attachmentKey = null, { refreshFirst = false } = {}) {
  if (typeof key !== "string") {
    return false;
  }
  const trimmed = key.trim();
  if (!trimmed) {
    return false;
  }
  const trimmedAtt =
    typeof attachmentKey === "string" && attachmentKey.trim().length > 0
      ? attachmentKey.trim()
      : null;

  if (!wasmReady || typeof znWasm.zinc_reveal_item !== "function") {
    pendingReveal = { itemKey: trimmed, attachmentKey: trimmedAtt, refreshFirst };
    return false;
  }

  void (async () => {
    if (refreshFirst && typeof triggerBridgeRefresh === "function") {
      try {
        await triggerBridgeRefresh();
      } catch {
        // Proceed with the current snapshot if refresh fails.
      }
    }
    let attToOpen = trimmedAtt;
    if (attToOpen) {
      await preloadAttachmentPdfIntoWasm(trimmed, attToOpen);
    } else {
      // Preload primary PDF in the background if the item has one (without forcing tab open unless asked).
      void preloadAttachmentPdfIntoWasm(trimmed, null);
    }
    znWasm.zinc_reveal_item(trimmed, attToOpen || undefined);
  })();
  return true;
}

function flushPendingRevealItem() {
  if (!wasmReady) {
    return;
  }
  if (pendingReveal) {
    const req = pendingReveal;
    pendingReveal = null;
    deliverRevealItem(req.itemKey, req.attachmentKey, { refreshFirst: req.refreshFirst });
    return;
  }
  // On cold launch with `?item=<key>&attachment=<att>` (or `#item=...&attachment=...`), preload the
  // PDF bytes and open the attachment right after `init()` finishes.
  const launch =
    parseRevealFromParams(window.location.search) || parseRevealFromParams(window.location.hash);
  if (launch && launch.attachmentKey) {
    deliverRevealItem(launch.itemKey, launch.attachmentKey, { refreshFirst: false });
  } else if (launch && launch.itemKey) {
    void preloadAttachmentPdfIntoWasm(launch.itemKey, null);
  }
}

/** Returns whether the app was ready to show it. */
function notifyWasmToast(title, detail, kind = "info") {
  if (wasmReady && typeof znWasm.zinc_notify_toast === "function") {
    znWasm.zinc_notify_toast(title, detail || undefined, kind);
    return true;
  }
  return false;
}

function installWebMetadataBridge() {
  globalThis.js_retrieve_metadata_for_pdfs = (keysJson) => {
    if (
      typeof chrome === "undefined" ||
      !chrome.runtime ||
      typeof chrome.runtime.sendMessage !== "function"
    ) {
      return false;
    }
    let attachmentKeys = [];
    try {
      const parsed = JSON.parse(keysJson);
      if (Array.isArray(parsed)) {
        attachmentKeys = parsed.filter((k) => typeof k === "string" && k.trim().length > 0);
      }
    } catch {
      return false;
    }
    if (attachmentKeys.length === 0) return false;

    void (async () => {
      try {
        const res = await chrome.runtime.sendMessage({
          type: "zinc:retrieveMetadata",
          attachmentKeys,
        });
        if (typeof triggerBridgeRefresh === "function") {
          try {
            await triggerBridgeRefresh();
          } catch {
            // Non-fatal; user still sees toast feedback.
          }
        }
        if (res && res.ok && res.found > 0) {
          if (typeof res.parentKey === "string" && res.parentKey.trim()) {
            deliverRevealItem(res.parentKey.trim(), null, { refreshFirst: false });
          }
          const heading =
            res.found === 1
              ? "Retrieved metadata for PDF"
              : `Retrieved metadata for ${res.found} PDFs`;
          const detail =
            res.found === 1 && typeof res.title === "string" && res.title.trim()
              ? res.title.trim()
              : res.failed > 0
                ? `${res.failed} could not be matched.`
                : undefined;
          notifyWasmToast(heading, detail, "success");
        } else {
          notifyWasmToast(
            "Could not retrieve metadata for PDF",
            res?.error || "No DOI, arXiv ID, ISBN, or matching title found in this PDF.",
            "warning",
          );
        }
      } catch (err) {
        notifyWasmToast(
          "Could not retrieve metadata for PDF",
          err instanceof Error ? err.message : String(err),
          "error",
        );
      }
    })();
    return true;
  };

  globalThis.js_retrieve_metadata_from_child_pdf = (parentKey, attachmentKey) => {
    if (
      typeof chrome === "undefined" ||
      !chrome.runtime ||
      typeof chrome.runtime.sendMessage !== "function"
    ) {
      return false;
    }
    const pKey = typeof parentKey === "string" ? parentKey.trim() : "";
    const aKey = typeof attachmentKey === "string" ? attachmentKey.trim() : "";
    if (!pKey || !aKey) return false;

    void (async () => {
      try {
        const res = await chrome.runtime.sendMessage({
          type: "zinc:retrieveMetadata",
          parentKey: pKey,
          attachmentKeys: [aKey],
        });
        if (typeof triggerBridgeRefresh === "function") {
          try {
            await triggerBridgeRefresh();
          } catch {
            // Non-fatal
          }
        }
        if (res && res.ok && res.found > 0) {
          deliverRevealItem(pKey, null, { refreshFirst: false });
          notifyWasmToast(
            "Retrieved metadata from PDF",
            typeof res.title === "string" && res.title.trim() ? res.title.trim() : undefined,
            "success",
          );
        } else {
          notifyWasmToast(
            "Could not retrieve metadata from PDF",
            res?.error || "No DOI, arXiv ID, ISBN, or matching title found in this PDF.",
            "info",
          );
        }
      } catch (err) {
        notifyWasmToast(
          "Could not retrieve metadata from PDF",
          err instanceof Error ? err.message : String(err),
          "error",
        );
      }
    })();
    return true;
  };

  globalThis.js_add_by_identifier = (identifier, collectionKey) => {
    if (
      typeof chrome === "undefined" ||
      !chrome.runtime ||
      typeof chrome.runtime.sendMessage !== "function"
    ) {
      return false;
    }
    const raw = typeof identifier === "string" ? identifier.trim() : "";
    if (!raw) return false;

    void (async () => {
      try {
        const res = await chrome.runtime.sendMessage({
          type: "zinc:addByIdentifier",
          identifier: raw,
          ...(typeof collectionKey === "string" && collectionKey.trim()
            ? { collectionKey: collectionKey.trim() }
            : {}),
        });
        if (typeof triggerBridgeRefresh === "function") {
          try {
            await triggerBridgeRefresh();
          } catch {
            // Non-fatal
          }
        }
        if (res && res.ok) {
          if (typeof res.key === "string" && res.key.trim()) {
            deliverRevealItem(res.key.trim(), null, { refreshFirst: false });
          }
          notifyWasmToast(
            res.duplicate ? "Already in Library" : "Added item by identifier",
            typeof res.title === "string" && res.title.trim() ? res.title.trim() : undefined,
            res.duplicate ? "info" : "success",
          );
        } else {
          notifyWasmToast(
            "Could not add item by identifier",
            res?.error || "No bibliographic record found.",
            "error",
          );
        }
      } catch (err) {
        notifyWasmToast(
          "Could not add item by identifier",
          err instanceof Error ? err.message : String(err),
          "error",
        );
      }
    })();
    return true;
  };
}

function installLiveRevealBridge() {
  installWebMetadataBridge();
  window.__zincRevealItem = (key, attachmentKey) =>
    deliverRevealItem(key, attachmentKey ?? null, { refreshFirst: true });

  window.addEventListener("hashchange", () => {
    const req = parseRevealFromParams(window.location.hash);
    if (req) {
      deliverRevealItem(req.itemKey, req.attachmentKey, { refreshFirst: true });
    }
  });

  if (
    typeof chrome !== "undefined" &&
    chrome.runtime &&
    chrome.runtime.onMessage &&
    typeof chrome.runtime.onMessage.addListener === "function"
  ) {
    chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
      if (msg && msg.type === "zinc:revealInWeb" && typeof msg.itemKey === "string") {
        const att =
          typeof msg.attachmentKey === "string" && msg.attachmentKey.trim().length > 0
            ? msg.attachmentKey.trim()
            : null;
        deliverRevealItem(msg.itemKey, att, { refreshFirst: true });
        try {
          sendResponse?.({ ok: true });
        } catch {
          // Ignore response errors if sender channel closed.
        }
        return false;
      }
      return undefined;
    });
  }
}

async function boot() {
  installLiveRevealBridge();
  const inExtension = isExtensionOrigin();
  const sqliteCtx = await setupSqliteBridge({ skipIdbLoad: inExtension });
  const bridgeCtx = await maybeInitExtensionBridge(sqliteCtx);
  activeBridgeCtx = bridgeCtx;
  await init();
  wasmReady = true;
  wireLiveBridgeRefresh(bridgeCtx, sqliteCtx);
  if (window.__zincDb && typeof window.__zincDb.refreshFromBridge === "function") {
    triggerBridgeRefresh = window.__zincDb.refreshFromBridge;
  }
  flushPendingRevealItem();
  installCanvasViewportSync();
  setLoadingHidden();
}

boot().catch(showStartupError);
