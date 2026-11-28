// MV3-compliant external ES module bootstrap for Zinc GPUI WebAssembly.
// Initializes @sqlite.org/sqlite-wasm, wires globalThis.js_sql_* for Rust's JsSqlBackend,
// optionally connects the Chrome/Edge extension bridge, and launches zn_gpui_web.

import sqlite3InitModule from "./sqlite/index.mjs";
import init from "./pkg/zn_gpui_web.js";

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
  const sqlite3 = await sqlite3InitModule({
    locateFile: (file) => new URL(`./sqlite/${file}`, import.meta.url).href,
  });

  const db = new sqlite3.oo1.DB(":memory:", "c");
  const handles = new Map([[1, db]]);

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
      return conn.changes();
    } finally {
      stmt.finalize();
    }
  };

  globalThis.js_sql_exec_batch = (handle, sql) => {
    const conn = getDb(handle);
    conn.exec(sql);
    return '{"ok":true}';
  };

  globalThis.js_sql_last_rowid = (handle) => {
    const conn = getDb(handle);
    return BigInt(sqlite3.capi.sqlite3_last_insert_rowid(conn.pointer));
  };

  return { sqlite3, db };
}

async function maybeInitExtensionBridge() {
  const params = new URLSearchParams(window.location.search);
  const isBrowserMode = params.get("mode") === "browser";
  const hasChromeRuntime =
    typeof globalThis.chrome !== "undefined" && Boolean(globalThis.chrome?.runtime?.id);

  if (!isBrowserMode && !hasChromeRuntime) {
    return null;
  }

  try {
    const { initExtensionBridge } = await import("./extension-bridge.js");
    return await initExtensionBridge();
  } catch (err) {
    console.warn("[zinc] extension bridge initialization failed:", err);
    return null;
  }
}

async function boot() {
  await setupSqliteBridge();
  await maybeInitExtensionBridge();
  await init();
  setLoadingHidden();
}

boot().catch(showStartupError);
