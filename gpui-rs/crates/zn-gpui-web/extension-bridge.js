// Chrome/Edge MV3 Extension bridge implementing the `CONTRACT.md` transport protocol.
//
// Connects either to:
//   - Native host: `chrome.runtime.connectNative("com.zotero_next.connector_host")` (desktop installed)
//   - Browser OPFS DB owner: `chrome.runtime.sendMessage({ zincEnsureDb: true })` +
//     `chrome.runtime.connect({ name: "zinc-db" })` (browser-only mode or `?mode=browser`)

export const HOST_NAME = "com.zotero_next.connector_host";
export const TEST_HOST_NAME = "com.zotero_next.connector_host_unregistered_test";
export const BROWSER_PORT_NAME = "zinc-db";

const INLINE_BYTES = 256 * 1024;
const UPLOAD_CHUNK = 1024 * 1024;
const NULL_BODY_STATUS = new Set([101, 204, 205, 304]);

const toBase64 = (bytes) => {
  let out = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    out += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(out);
};

const fromBase64 = (text) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));

export function resolveHostName(search, isTestExtension) {
  const param = new URLSearchParams(search || "").get("host");
  if (param && /^com\.zotero_next\.[a-z0-9_.]+$/.test(param)) {
    return param;
  }
  return isTestExtension ? TEST_HOST_NAME : HOST_NAME;
}

function getRuntime() {
  return typeof globalThis.chrome !== "undefined" ? globalThis.chrome?.runtime : undefined;
}

function getLocationSearch() {
  return typeof globalThis.window !== "undefined" ? globalThis.window.location?.search || "" : "";
}

function dispatchBridgeEvent(name, detail) {
  if (typeof globalThis.window === "undefined" || typeof CustomEvent === "undefined") {
    return;
  }
  try {
    globalThis.window.dispatchEvent(new CustomEvent(name, { detail }));
  } catch {
    // Non-fatal in restricted contexts.
  }
}

function isTestManifest(runtime) {
  try {
    const manifest = runtime?.getManifest?.();
    return Boolean(manifest && manifest.zinc_test === true);
  } catch {
    return false;
  }
}

export async function ensureBrowserDb(runtime) {
  if (!runtime?.sendMessage) {
    throw new Error("Chrome extension runtime is unavailable");
  }
  const reply = await runtime.sendMessage({ zincEnsureDb: true });
  if (!reply || reply.ok !== true) {
    throw new Error(reply?.error || "Failed to start Zinc browser database");
  }
  return reply;
}

function createPortTransport(openPort, opts = {}) {
  let port = null;
  let nextId = 1;
  const pending = new Map();
  const changeListeners = new Set();

  const finish = (id, entry) => {
    pending.delete(id);
    const total = entry.chunks.reduce((acc, c) => acc + c.length, 0);
    const body = new Uint8Array(total);
    let offset = 0;
    for (const chunk of entry.chunks) {
      body.set(chunk, offset);
      offset += chunk.length;
    }
    const status = entry.head.status;
    entry.resolve(
      new Response(NULL_BODY_STATUS.has(status) ? null : body, {
        status,
        headers: entry.head.headers,
      }),
    );
  };

  const ensurePort = async () => {
    if (port) return port;
    const nextPort = await openPort();
    port = nextPort;

    nextPort.onMessage.addListener((msg) => {
      if (msg?.t === "changed") {
        for (const fn of changeListeners) {
          try {
            fn(msg.dataVersion);
          } catch (err) {
            console.error("[zinc-extension-bridge] change listener error:", err);
          }
        }
        return;
      }

      const entry = pending.get(msg?.id);
      if (!entry) return;

      if (msg.t === "res") {
        entry.head = {
          status: msg.status,
          headers: msg.headers ?? {},
          n: msg.n ?? 0,
        };
        if (!entry.head.n) {
          finish(msg.id, entry);
        }
      } else if (msg.t === "rc" && entry.head) {
        entry.chunks[msg.seq] = fromBase64(msg.data);
        if (++entry.got === entry.head.n) {
          finish(msg.id, entry);
        }
      }
    });

    nextPort.onDisconnect.addListener(() => {
      if (port === nextPort) port = null;
      const reason = getRuntime()?.lastError?.message || "disconnected";
      const peer = opts.peer || "Zinc Connector host";
      const err = new Error(
        /not found|forbidden|not allowed/i.test(reason)
          ? `${peer} is not installed or does not allow this extension (${reason})`
          : `${peer} disconnected (${reason})`,
      );
      for (const entry of pending.values()) {
        entry.reject(err);
      }
      pending.clear();
    });

    return nextPort;
  };

  const sendRequest = async ({
    method = "api",
    http = "GET",
    path = "/",
    headers = {},
    bodyBytes = null,
    signal,
  } = {}) => {
    const activePort = await ensurePort();
    const id = nextId++;
    let wireBody;

    if (bodyBytes && bodyBytes.length > INLINE_BYTES) {
      const uid = `lib${id}`;
      const chunks = Math.ceil(bodyBytes.length / UPLOAD_CHUNK);
      for (let seq = 0; seq < chunks; seq++) {
        activePort.postMessage({
          t: "up",
          uid,
          seq,
          last: seq === chunks - 1,
          data: toBase64(bodyBytes.subarray(seq * UPLOAD_CHUNK, (seq + 1) * UPLOAD_CHUNK)),
        });
      }
      wireBody = { kind: "upload", uid };
    } else if (bodyBytes && bodyBytes.length > 0) {
      const contentType = headers["content-type"] || headers["Content-Type"] || "";
      wireBody = /json|^text\//i.test(contentType)
        ? { kind: "text", text: new TextDecoder().decode(bodyBytes) }
        : { kind: "b64", data: toBase64(bodyBytes) };
    }

    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject, head: null, chunks: [], got: 0 });
      if (signal) {
        signal.addEventListener(
          "abort",
          () => {
            if (pending.delete(id)) {
              reject(signal.reason ?? new DOMException("aborted", "AbortError"));
            }
          },
          { once: true },
        );
      }
      activePort.postMessage({
        t: "req",
        id,
        method,
        http,
        path,
        headers,
        body: wireBody,
      });
    });
  };

  const onChanged = (listener) => {
    if (typeof listener !== "function") {
      return () => {};
    }
    changeListeners.add(listener);
    return () => changeListeners.delete(listener);
  };

  return { sendRequest, onChanged };
}

export async function initExtensionBridge(options = {}) {
  const runtime = getRuntime();
  const search = getLocationSearch();
  const params = new URLSearchParams(search);
  const requestedMode = options.mode || params.get("mode");

  if (!runtime?.id) {
    if (typeof globalThis.window !== "undefined") {
      globalThis.window.__ZINC_EXTENSION_BRIDGE__ = null;
    }
    return null;
  }

  const createBrowserTransport = () =>
    createPortTransport(
      async () => {
        await ensureBrowserDb(runtime);
        return runtime.connect({ name: BROWSER_PORT_NAME });
      },
      { peer: "Zinc browser library" },
    );

  const createNativeTransport = () => {
    const hostName = resolveHostName(search, isTestManifest(runtime));
    return createPortTransport(
      async () => runtime.connectNative(hostName),
      { peer: "Zinc Connector host" },
    );
  };

  let mode = requestedMode === "browser" ? "browser" : "native";
  let transport = mode === "browser" ? createBrowserTransport() : createNativeTransport();
  let connected = false;

  if (mode === "native") {
    try {
      const res = await transport.sendRequest({ method: "ping", http: "GET", path: "/ping" });
      if (!res.ok) {
        throw new Error(`Native host ping returned ${res.status}`);
      }
      connected = true;
    } catch (err) {
      if (/not found/i.test(String(err))) {
        mode = "browser";
        transport = createBrowserTransport();
        try {
          await ensureBrowserDb(runtime);
          connected = true;
        } catch (dbErr) {
          console.warn("[zinc-extension-bridge] browser DB ensure failed:", dbErr);
        }
      } else {
        console.warn("[zinc-extension-bridge] native host unavailable:", err);
      }
    }
  } else {
    try {
      await ensureBrowserDb(runtime);
      connected = true;
    } catch (err) {
      console.warn("[zinc-extension-bridge] browser DB ensure failed:", err);
    }
  }

  const localHooks = {
    serializeDb: typeof options.serializeDb === "function" ? options.serializeDb : null,
    flushPersistence: typeof options.flushPersistence === "function" ? options.flushPersistence : null,
    onSync: typeof options.onSync === "function" ? options.onSync : null,
  };

  const bridge = {
    mode,
    connected,
    lastDataVersion: null,
    lastSyncAt: null,
    lastState: null,

    registerLocalHooks(hooks = {}) {
      if (typeof hooks.serializeDb === "function") {
        localHooks.serializeDb = hooks.serializeDb;
      }
      if (typeof hooks.flushPersistence === "function") {
        localHooks.flushPersistence = hooks.flushPersistence;
      }
      if (typeof hooks.onSync === "function") {
        localHooks.onSync = hooks.onSync;
      }
    },

    async request(method, path, init = {}) {
      const http = (init.method || init.http || "GET").toUpperCase();
      const headers = {};
      if (init.headers) {
        new Headers(init.headers).forEach((v, k) => {
          headers[k] = v;
        });
      }
      let bodyBytes = null;
      if (init.body != null && http !== "GET" && http !== "HEAD") {
        if (init.body instanceof Uint8Array) {
          bodyBytes = init.body;
        } else if (init.body instanceof ArrayBuffer) {
          bodyBytes = new Uint8Array(init.body);
        } else if (typeof init.body === "string") {
          bodyBytes = new TextEncoder().encode(init.body);
        } else {
          bodyBytes = new Uint8Array(await new Response(init.body).arrayBuffer());
        }
      }
      return transport.sendRequest({
        method,
        http,
        path,
        headers,
        bodyBytes,
        signal: init.signal,
      });
    },

    apiFetch(path, init = {}) {
      return bridge.request("api", path, init);
    },

    ping() {
      return bridge.request("ping", "/ping");
    },

    getBrowserState() {
      return bridge.apiFetch("/api/browser/state");
    },

    exportBrowserLibrary() {
      return bridge.apiFetch("/api/browser/export");
    },

    async exportLibrarySnapshot() {
      try {
        if (bridge.mode === "browser") {
          const res = await bridge.exportBrowserLibrary();
          if (res.ok) {
            const bytes = new Uint8Array(await res.arrayBuffer());
            bridge.connected = true;
            return {
              ok: true,
              mode: bridge.mode,
              status: res.status,
              contentType: res.headers.get("content-type") || "application/zip",
              bytes,
              dataVersion: bridge.lastDataVersion,
            };
          }
          return {
            ok: false,
            mode: bridge.mode,
            status: res.status,
            error: `Browser export returned HTTP ${res.status}`,
            bytes: localHooks.serializeDb ? localHooks.serializeDb() : null,
            dataVersion: bridge.lastDataVersion,
          };
        }

        const [itemsRes, collectionsRes] = await Promise.all([
          bridge.apiFetch("/api/items?limit=10000"),
          bridge.apiFetch("/api/collections"),
        ]);
        const items = itemsRes.ok ? await itemsRes.json().catch(() => null) : null;
        const collections = collectionsRes.ok ? await collectionsRes.json().catch(() => null) : null;
        bridge.connected = itemsRes.ok || collectionsRes.ok;
        return {
          ok: bridge.connected,
          mode: bridge.mode,
          status: itemsRes.status,
          items,
          collections,
          bytes: localHooks.serializeDb ? localHooks.serializeDb() : null,
          dataVersion: bridge.lastDataVersion,
        };
      } catch (err) {
        const localBytes = (() => {
          try {
            return localHooks.serializeDb ? localHooks.serializeDb() : null;
          } catch {
            return null;
          }
        })();
        return {
          ok: false,
          mode: bridge.mode,
          error: err instanceof Error ? err.message : String(err),
          bytes: localBytes,
          dataVersion: bridge.lastDataVersion,
        };
      }
    },

    async syncFromBridge() {
      try {
        let state = null;
        if (bridge.mode === "browser") {
          const res = await bridge.getBrowserState();
          if (!res.ok) {
            bridge.connected = false;
            return {
              ok: false,
              mode: bridge.mode,
              connected: false,
              status: res.status,
              dataVersion: bridge.lastDataVersion,
              error: `Browser state returned HTTP ${res.status}`,
            };
          }
          state = await res.json().catch(() => null);
          bridge.connected = true;
        } else {
          const pingRes = await bridge.ping();
          if (!pingRes.ok) {
            bridge.connected = false;
            return {
              ok: false,
              mode: bridge.mode,
              connected: false,
              status: pingRes.status,
              dataVersion: bridge.lastDataVersion,
              error: `Native host ping returned HTTP ${pingRes.status}`,
            };
          }
          const pingBody = await pingRes.json().catch(() => ({ ok: true }));
          const collectionsRes = await bridge.apiFetch("/api/collections").catch(() => null);
          const collections = collectionsRes?.ok ? await collectionsRes.json().catch(() => null) : null;
          state = {
            host: pingBody,
            collectionsCount: Array.isArray(collections) ? collections.length : null,
          };
          bridge.connected = true;
        }

        bridge.lastState = state;
        bridge.lastSyncAt = Date.now();
        if (state && typeof state.dataVersion === "number") {
          bridge.lastDataVersion = state.dataVersion;
        }

        const result = {
          ok: true,
          mode: bridge.mode,
          connected: bridge.connected,
          dataVersion: bridge.lastDataVersion,
          state,
          syncedAt: bridge.lastSyncAt,
        };

        if (localHooks.onSync) {
          try {
            await localHooks.onSync(result);
          } catch {
            // Keep bridge sync resilient to listener errors.
          }
        }
        dispatchBridgeEvent("zinc:bridge-sync", result);
        return result;
      } catch (err) {
        bridge.connected = false;
        return {
          ok: false,
          mode: bridge.mode,
          connected: false,
          dataVersion: bridge.lastDataVersion,
          error: err instanceof Error ? err.message : String(err),
        };
      }
    },

    moveState() {
      return runtime.sendMessage({ zincMoveState: true });
    },

    moveBrowserLibrary() {
      return runtime.sendMessage({ zincMoveLibrary: true });
    },

    onChanged: transport.onChanged,
  };

  // Track pushed `{ t: "changed", dataVersion }` frames from the extension DB owner.
  transport.onChanged((dataVersion) => {
    if (typeof dataVersion === "number") {
      bridge.lastDataVersion = dataVersion;
    }
    dispatchBridgeEvent("zinc:bridge-changed", {
      mode: bridge.mode,
      dataVersion: bridge.lastDataVersion,
    });
  });

  if (typeof globalThis.window !== "undefined") {
    globalThis.window.__ZINC_EXTENSION_BRIDGE__ = bridge;
  }
  return bridge;
}
