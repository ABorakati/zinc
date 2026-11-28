// MV3-compliant external ES module bootstrap for Zinc GPUI WebAssembly.
// Initializes @sqlite.org/sqlite-wasm with IndexedDB persistence (standalone web mode),
// wires globalThis.js_sql_* for Rust's JsSqlBackend, optionally connects the Chrome/Edge
// extension bridge (`CONTRACT.md`), synchronizes canvas viewport geometry with `gpui_web`,
// and launches zn_gpui_web.

import sqlite3InitModule from "./sqlite/index.mjs";
import init from "./pkg/zn_gpui_web.js";

const IDB_NAME = "zinc-web-storage";
const IDB_VERSION = 1;
const IDB_STORE = "databases";
const IDB_KEY = "main";
const PERSIST_DEBOUNCE_MS = 250;

const MUTATING_SQL_RE =
  /^\s*(?:INSERT|UPDATE|DELETE|REPLACE|CREATE|ALTER|DROP|VACUUM|COMMIT|RELEASE|REINDEX|ANALYZE)\b/i;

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
// IndexedDB SQLite persistence (fails silently to pure :memory: if blocked)
// ---------------------------------------------------------------------------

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
  const copy = bytes.slice();
  // WAL-mode databases (header bytes 18-19 === 2) cannot be deserialized into :memory:.
  if (copy[18] === 2) copy[18] = 1;
  if (copy[19] === 2) copy[19] = 1;

  const p = sqlite3.wasm.allocFromTypedArray(copy);
  const flags =
    sqlite3.capi.SQLITE_DESERIALIZE_FREEONCLOSE |
    sqlite3.capi.SQLITE_DESERIALIZE_RESIZEABLE;
  const rc = sqlite3.capi.sqlite3_deserialize(
    db.pointer,
    "main",
    p,
    copy.byteLength,
    copy.byteLength,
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

async function setupSqliteBridge() {
  const params = new URLSearchParams(window.location.search);
  const resetParam = params.get("reset");
  const shouldReset = resetParam === "1" || resetParam === "true";

  if (shouldReset) {
    await idbDeleteBytes(IDB_KEY);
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
  if (!shouldReset) {
    try {
      const saved = await idbLoadBytes(IDB_KEY);
      if (saved && saved.byteLength > 0) {
        restoredFromIdb = deserializeMainDb(sqlite3, db, saved);
      }
    } catch {
      restoredFromIdb = false;
    }
  }

  let persistEnabled = true;
  let persistTimer = null;
  let persistDirty = false;
  let persistInFlight = false;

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
    try {
      const snapshot = exportMainBytes();
      if (snapshot.byteLength > 0) {
        return await idbSaveBytes(snapshot, IDB_KEY);
      }
      return false;
    } catch {
      return false;
    } finally {
      persistInFlight = false;
      if (persistDirty && persistEnabled) {
        schedulePersist();
      }
    }
  };

  const schedulePersist = () => {
    if (!persistEnabled) return;
    persistDirty = true;
    if (persistTimer !== null) {
      clearTimeout(persistTimer);
    }
    persistTimer = setTimeout(() => {
      persistTimer = null;
      void flushPersistence();
    }, PERSIST_DEBOUNCE_MS);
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
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") {
      flushOnHide();
    }
  });

  const resetDemoDb = async (opts = {}) => {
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
    exportBytes: exportMainBytes,
    flushPersistence,
    resetDemoDb,
  };

  const getDb = (handle) => {
    const found = handles.get(handle);
    if (!found) {
      throw new Error(`Unknown SQLite handle: ${handle}`);
    }
    return found;
  };

  globalThis.js_sql_query = (handle, sql, paramsJson) => {
    const conn = getDb(handle);
    const stmt = conn.prepare(sql);
    try {
      bindSqlParams(stmt, paramsJson);
      const colCount = stmt.columnCount;
      const colNames = colCount > 0 ? stmt.getColumnNames() : [];
      const rows = [];
      while (stmt.step()) {
        const vals = stmt.get([]);
        const cols = new Array(colNames.length);
        for (let i = 0; i < colNames.length; i++) {
          cols[i] = [colNames[i], encodeSqlCell(vals[i])];
        }
        rows.push({ cols });
      }
      return JSON.stringify(rows);
    } finally {
      stmt.finalize();
    }
  };

  globalThis.js_sql_exec = (handle, sql, paramsJson) => {
    const conn = getDb(handle);
    const stmt = conn.prepare(sql);
    try {
      bindSqlParams(stmt, paramsJson);
      stmt.step();
      const changed = conn.changes();
      if (handle === 1 && (changed > 0 || isMutatingSql(sql))) {
        schedulePersist();
      }
      return changed;
    } finally {
      stmt.finalize();
    }
  };

  globalThis.js_sql_exec_batch = (handle, sql) => {
    const conn = getDb(handle);
    conn.exec(sql);
    if (handle === 1 && (conn.changes() > 0 || isMutatingSql(sql))) {
      schedulePersist();
    }
    return '{"ok":true}';
  };

  globalThis.js_sql_last_rowid = (handle) => {
    const conn = getDb(handle);
    return BigInt(sqlite3.capi.sqlite3_last_insert_rowid(conn.pointer));
  };

  return { sqlite3, db, restoredFromIdb, exportMainBytes, flushPersistence };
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

async function maybeInitExtensionBridge(sqliteCtx) {
  const params = new URLSearchParams(window.location.search);
  const isBrowserMode = params.get("mode") === "browser";
  const hasChromeRuntime =
    typeof globalThis.chrome !== "undefined" && Boolean(globalThis.chrome?.runtime?.id);

  if (!isBrowserMode && !hasChromeRuntime) {
    window.__ZINC_EXTENSION_BRIDGE__ = null;
    return null;
  }

  try {
    const { initExtensionBridge } = await import("./extension-bridge.js");
    const bridge = await initExtensionBridge({
      serializeDb: sqliteCtx?.exportMainBytes,
      flushPersistence: sqliteCtx?.flushPersistence,
    });
    if (bridge) {
      bridge.onChanged(() => {
        void bridge.syncFromBridge();
      });
      // Warm bridge state in the background without blocking first paint.
      void bridge.syncFromBridge();
    }
    return bridge;
  } catch (err) {
    console.warn("[zinc] extension bridge initialization failed:", err);
    window.__ZINC_EXTENSION_BRIDGE__ = null;
    return null;
  }
}

async function boot() {
  const sqliteCtx = await setupSqliteBridge();
  await maybeInitExtensionBridge(sqliteCtx);
  await init();
  installCanvasViewportSync();
  setLoadingHidden();
}

boot().catch(showStartupError);
