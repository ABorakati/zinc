// The browser library's database owner: a dedicated module worker, started by offscreen.js. It opens the library with SQLite
// WebAssembly on the opfs-sahpool VFS (no SharedArrayBuffer needed), runs the Rust core (zn-core-wasm: schema migrations and the
// library's /api routes) over that database, and answers the native host's frame protocol (CONTRACT.md "Transport"), so the library
// tab and the connector only change how they connect.
//
// Messages in (from offscreen.js):  {p, m}  m = a frame from the port numbered p: {t:"hello"|"req"|"up"|"drop", ...}; {p, gone: true}
// Messages out:  {t:"ready"} | {t:"failed", error} | {p, m}  m = {t:"res", id, status, headers, n} then n x {t:"rc", id, seq, data}
//                (base64), {t:"hello", ...}  | {t:"changed", dataVersion}  (no p: to every port)
// Built by gpui-rs/scripts/build-wasm-app.* next to sqlite/ and core-wasm/ (no bundler, no shared chunks, no blob: URLs).
import sqlite3InitModule from "./sqlite/index.mjs";
import initCore, {
	wasm_migrate,
	wasm_route_api,
	wasm_connector_request,
	wasm_browser_api,
	wasm_browser_export,
	wasm_browser_export_summary,
	wasm_extract_next,
	wasm_pending_extractions,
} from "./core-wasm/zn_core_wasm.js";

const POOL_DIR = ".zinc-sahpool";
/** The database's name inside the pool. The core sees it as the library of this extension origin. */
const LIBRARY = "/zinc/library.sqlite";
/** The one SQLite connection the core's `JsSqlBackend` handle 1 points at. */
const HANDLE = 1;
/** Raw bytes per response chunk (base64 makes it 4/3 larger, under Chrome's 1 MB per message). */
const CHUNK = 600_000;
/** What the extension sees as the "Zotero" version (the connector only shows it in a few messages). */
const ZOTERO_VERSION_HEADER = "7.0.0-zotero-next";
const JSON_HEADERS = { "Content-Type": "application/json", "X-Zotero-Version": ZOTERO_VERSION_HEADER };

/** /api/integrations (tokens of connected services) and /api/sync (the local Zotero sync) do not exist in the browser library. */
const API_REFUSED = /^\/api\/(sync|integrations)(\/|$)/;
// Methods in none of the lists below (getTranslators, getTranslatorCode, revealInApp, unknown names) answer 404: the connector has its
// own translator source in browser mode, and there is no app to reveal an item in.
/** Connector methods, all run by the Rust core over the library (`wasm_connector_request`): ping and the other library-free ones, the saves, the popup's session actions. */
const CONNECTOR = new Set([
	"ping",
	"getClientHostnames",
	"proxies",
	"delaySync",
	"getSelectedCollection",
	"saveItems",
	"saveSnapshot",
	"saveSingleFile",
	"saveAttachment",
	"saveStandaloneAttachment",
	"saveAttachmentFromResolver",
	"getRecognizedItem",
	"hasAttachmentResolvers",
	"updateSession",
	"import",
	"installStyle",
	"sessionItems",
	"trashSession",
	"cancelSession",
]);

const enc = new TextEncoder();
const post = (m) => self.postMessage(m);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const toB64 = (bytes) => {
	let out = "";
	for (let i = 0; i < bytes.length; i += 0x8000) out += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
	return btoa(out);
};
const fromB64 = (text) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));

class HttpError extends Error {
	constructor(status, message) {
		super(message);
		this.status = status;
	}
}
const json = (status, value) => ({ status, headers: { ...JSON_HEADERS }, body: enc.encode(JSON.stringify(value)) });

// ---------------------------------------------------------------------------
// SQLite WASM <-> the Rust core's JsSqlBackend (globalThis.js_sql_*, called by zn-core-wasm)
// ---------------------------------------------------------------------------

let sqlite3 = null;
let db = null;

/** Connections other than the library's: the data folder being imported (handles 2 and 3). */
const scratch = new Map();

const getDb = (handle) => {
	if (handle === HANDLE) {
		if (!db) throw new Error(`Unknown SQLite handle: ${handle}`);
		return db;
	}
	const d = scratch.get(handle);
	if (!d) throw new Error(`Unknown SQLite handle: ${handle}`);
	return d;
};

const encodeSqlCell = (value) => {
	if (value === null || value === undefined) return null;
	if (value instanceof Uint8Array) return { __blob__: Array.from(value) };
	if (typeof value === "bigint") return Number(value);
	return value;
};

const bindSqlParams = (stmt, paramsJson) => {
	if (!paramsJson || paramsJson === "[]") return;
	const params = JSON.parse(paramsJson);
	if (!Array.isArray(params)) return;
	for (let i = 0; i < params.length; i++) {
		const val = params[i];
		if (val === null || val === undefined) stmt.bind(i + 1, null);
		else if (Array.isArray(val)) stmt.bind(i + 1, new Uint8Array(val));
		else if (typeof val === "boolean") stmt.bind(i + 1, val ? 1 : 0);
		else stmt.bind(i + 1, val);
	}
};

globalThis.js_sql_query = (handle, sql, paramsJson) => {
	const stmt = getDb(handle).prepare(sql);
	try {
		bindSqlParams(stmt, paramsJson);
		const names = stmt.columnCount > 0 ? stmt.getColumnNames() : [];
		const rows = [];
		while (stmt.step()) {
			const vals = stmt.get([]);
			rows.push({ cols: names.map((name, i) => [name, encodeSqlCell(vals[i])]) });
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
	getDb(handle).exec(sql);
	return '{"ok":true}';
};

globalThis.js_sql_last_rowid = (handle) => BigInt(sqlite3.capi.sqlite3_last_insert_rowid(getDb(handle).pointer));

globalThis.js_sql_open_memory = (handle) => {
	scratch.set(handle, new sqlite3.oo1.DB(":memory:", "c"));
};

/** Open a database file of the file store (the data folder being imported) as its own in-memory connection. */
globalThis.js_sql_open_image = (handle, path) => {
	const bytes = new Uint8Array(globalThis.js_fs_read(path));
	// a WAL-mode file (Zotero's own zotero.sqlite) cannot be opened from memory: its main file alone is a consistent rollback-journal database
	if (bytes.length > 19 && bytes[18] === 2 && bytes[19] === 2) {
		bytes[18] = 1;
		bytes[19] = 1;
	}
	const d = new sqlite3.oo1.DB(":memory:", "c");
	const mem = sqlite3.wasm.allocFromTypedArray(bytes);
	const rc = sqlite3.capi.sqlite3_deserialize(
		d.pointer,
		"main",
		mem,
		bytes.length,
		bytes.length,
		sqlite3.capi.SQLITE_DESERIALIZE_FREEONCLOSE | sqlite3.capi.SQLITE_DESERIALIZE_RESIZEABLE,
	);
	if (rc) {
		d.close();
		throw new Error(`that is not a SQLite database (${sqlite3.capi.sqlite3_js_rc_str(rc)})`);
	}
	scratch.set(handle, d);
};

globalThis.js_sql_close = (handle) => {
	const d = scratch.get(handle);
	if (!d) return;
	scratch.delete(handle);
	d.close();
};

/** The database as SQLite holds it now, including the changes of an open transaction (sqlite3_serialize reads through the pager). */
globalThis.js_sql_serialize = (handle) => sqlite3.capi.sqlite3_js_db_export(getDb(handle).pointer);

// ---------------------------------------------------------------------------
// The durable file store (globalThis.js_fs_*, called by zn-core-wasm): attachment files and the import folder
// ---------------------------------------------------------------------------
// One SQLite database in the same pool (/zinc/files.sqlite): files(path, data, mtime, name) and dirs(path, name). `path` is the lower-cased
// lookup key and the primary key (paths are looked up case-insensitively, as on Windows and macOS); `name` keeps the case a path was
// first written with, and listings answer with it. This is the layout of the old browser edition's file store, so an existing browser
// library keeps its attachments.

const FILES = "/zinc/files.sqlite";
let files = null;
const knownDirs = new Set();

function openFileStore(pool) {
	files = new pool.OpfsSAHPoolDb(FILES);
	files.exec(
		"CREATE TABLE IF NOT EXISTS files (path TEXT PRIMARY KEY, data BLOB NOT NULL, mtime INTEGER NOT NULL, name TEXT);" +
		"CREATE TABLE IF NOT EXISTS dirs (path TEXT PRIMARY KEY, name TEXT);",
	);
	// a store from before `name` existed: the lower-cased path is the best name there is
	for (const table of ["files", "dirs"]) {
		try {
			files.exec(`SELECT name FROM ${table} LIMIT 0`);
		} catch {
			files.transaction(() => {
				files.exec(`ALTER TABLE ${table} ADD COLUMN name TEXT`);
				files.exec(`UPDATE ${table} SET name = path WHERE name IS NULL`);
			});
		}
	}
}

const store = () => {
	if (!files) throw new Error("the file store is not open yet");
	return files;
};
/** A path as the store spells it: forward slashes, one leading slash, no trailing slash. */
const fsNorm = (p) => {
	let s = String(p).replace(/\\/g, "/").replace(/\/{2,}/g, "/");
	if (s.length > 1 && s.endsWith("/")) s = s.slice(0, -1);
	return s.startsWith("/") ? s : `/${s}`;
};
const fsKey = (p) => fsNorm(p).toLowerCase();
/** The proper ancestors of a path as [key, name] pairs ("/a/B/c" gives ["/a", "/a"], ["/a/b", "/a/B"]). */
const fsAncestors = (o) => {
	const out = [];
	for (let i = o.indexOf("/", 1); i !== -1; i = o.indexOf("/", i + 1)) {
		const n = o.slice(0, i);
		out.push([n.toLowerCase(), n]);
	}
	return out;
};
/** Make the ancestors of `o` (and `o` itself when `self`) exist; a folder that exists keeps its name. */
const ensureDirs = (o, self = false) => {
	const list = self ? [...fsAncestors(o), [o.toLowerCase(), o]] : fsAncestors(o);
	for (const [k, name] of list) {
		if (knownDirs.has(k)) continue;
		store().exec({ sql: "INSERT OR IGNORE INTO dirs(path, name) VALUES (?, ?)", bind: [k, name] });
		knownDirs.add(k);
	}
};
/** The rows under a folder: every path with the prefix "<k>/" (the range ["<k>/", "<k>0") since "0" follows "/"). */
const fsRange = (k) => [`${k}/`, `${k}0`];

globalThis.js_fs_write = (path, data) => {
	const o = fsNorm(path);
	const f = store();
	f.transaction(() => {
		ensureDirs(o);
		f.exec({
			sql: "INSERT INTO files(path, data, mtime, name) VALUES (?, ?, ?, ?) ON CONFLICT(path) DO UPDATE SET data = excluded.data, mtime = excluded.mtime",
			bind: [o.toLowerCase(), data, Date.now(), o],
		});
	});
};

globalThis.js_fs_read = (path) => {
	const v = store().selectValue("SELECT data FROM files WHERE path = ?", [fsKey(path)]);
	if (v === undefined) throw new Error(`no such file: ${path}`);
	return v instanceof Uint8Array ? v : new Uint8Array(v ?? []);
};

globalThis.js_fs_exists = (path) => {
	try {
		const k = fsKey(path);
		const f = store();
		return f.selectValue("SELECT 1 FROM files WHERE path = ?", [k]) !== undefined || f.selectValue("SELECT 1 FROM dirs WHERE path = ?", [k]) !== undefined;
	} catch {
		return false;
	}
};

/** Remove a file, or a folder with everything in it. */
globalThis.js_fs_remove = (path) => {
	const k = fsKey(path);
	const [lo, hi] = fsRange(k);
	const f = store();
	f.transaction(() => {
		f.exec({ sql: "DELETE FROM files WHERE path = ? OR (path > ? AND path < ?)", bind: [k, lo, hi] });
		f.exec({ sql: "DELETE FROM dirs WHERE path = ? OR (path > ? AND path < ?)", bind: [k, lo, hi] });
	});
	knownDirs.clear();
};

globalThis.js_fs_mkdir = (path) => {
	store().transaction(() => ensureDirs(fsNorm(path), true));
};

/** The names directly under a folder, as a JSON array. Throws for a path that is not a folder (a file, or nothing). */
globalThis.js_fs_readdir = (path) => {
	const k = fsKey(path);
	const f = store();
	if (f.selectValue("SELECT 1 FROM dirs WHERE path = ?", [k]) === undefined) throw new Error(`not a folder: ${path}`);
	const [lo, hi] = fsRange(k);
	const names = new Set();
	for (const table of ["files", "dirs"])
		f.exec({
			sql: `SELECT name FROM ${table} WHERE path > ? AND path < ?`,
			bind: [lo, hi],
			rowMode: "array",
			callback: (row) => {
				names.add(String(row[0]).slice(k.length + 1).split("/")[0]);
			},
		});
	return JSON.stringify([...names]);
};

globalThis.js_fs_size = (path) => {
	const n = store().selectValue("SELECT length(data) FROM files WHERE path = ?", [fsKey(path)]);
	if (n === undefined) throw new Error(`no such file: ${path}`);
	return Number(n);
};
// ---------------------------------------------------------------------------
// Opening the library
// ---------------------------------------------------------------------------

async function open() {
	// The module tries its "opfs" and "opfs-wl" VFSs first when SharedArrayBuffer exists, and logs errors when their async worker
	// cannot start (an extension page is not cross-origin isolated). This uses the sahpool VFS, which needs none of that.
	globalThis.SharedArrayBuffer = undefined;
	sqlite3 = await sqlite3InitModule({ locateFile: (file) => new URL(`./sqlite/${file}`, import.meta.url).href });
	await initCore();

	// The pool belongs to one context at a time: right after a reload the previous owner may still hold it, so a failed install is
	// retried for a few seconds.
	let pool = null;
	let last;
	for (let i = 0; i < 40 && !pool; i++) {
		try {
			pool = await sqlite3.installOpfsSAHPoolVfs({
				directory: POOL_DIR,
				name: "opfs-sahpool",
				initialCapacity: 12,
				clearOnInit: false,
				forceReinitIfPreviouslyFailed: true,
			});
		} catch (e) {
			last = e;
			await sleep(250);
		}
	}
	if (!pool) throw new Error(`cannot open the browser library's storage: ${last instanceof Error ? last.message : last}`);

	db = new pool.OpfsSAHPoolDb(LIBRARY);
	wasm_migrate(HANDLE);
	db.exec("PRAGMA foreign_keys = ON");
	await pool.reserveMinimumCapacity(16);
	openFileStore(pool);
}

const ready = open().then(
	() => post({ t: "ready" }),
	(e) => {
		post({ t: "failed", error: String(e instanceof Error ? e.message : e) });
		throw e;
	},
);
ready.catch(() => { });

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/** The library's size, as the connector and the library tab ask for it (GET /api/browser/state): is it empty, and what version is it. */
function libraryState() {
	const count = (sql) => Number(db.selectValue(sql));
	return {
		mode: "browser",
		items: count("SELECT count(*) FROM items"),
		topLevelItems: count("SELECT count(*) FROM items WHERE parent_key IS NULL OR parent_key = ''"),
		collections: count("SELECT count(*) FROM collections"),
		dataVersion: Number(db.selectValue("SELECT total_changes()")),
	};
}

const EMPTY = new Uint8Array(0);

function takeUpload(uploads, uid) {
	const bytes = uploads.get(String(uid));
	if (!bytes) throw new HttpError(400, "the uploaded body did not arrive");
	return bytes;
}

/** Every upload a body refers to (so the ones a request never consumed can be freed). */
const uploadIds = (body) =>
	!body
		? []
		: body.kind === "upload"
			? [String(body.uid)]
			: body.kind === "form"
				? Object.values(body.fields ?? {})
					.filter((f) => f && f.upload != null)
					.map((f) => String(f.upload))
				: [];

/** The multipart body of a `form` frame (the connector's saveSingleFile and import): text fields, and files; a field with `asText` is sent as text. */
async function formBody(fields, uploads) {
	const fd = new FormData();
	for (const [name, f] of Object.entries(fields ?? {})) {
		if (f && typeof f.text === "string") {
			fd.append(name, f.text);
			continue;
		}
		const bytes = f && typeof f.b64 === "string" ? fromB64(f.b64) : f && f.upload != null ? takeUpload(uploads, f.upload) : null;
		if (!bytes) throw new HttpError(400, "a form field has no content");
		if (f.asText) fd.append(name, new TextDecoder().decode(bytes));
		else fd.append(name, new Blob([bytes], { type: f.type || "application/octet-stream" }), f.filename || name);
	}
	// the Request builds the multipart body and its boundary
	const probe = new Request("http://127.0.0.1/", { method: "POST", body: fd });
	return { bytes: new Uint8Array(await probe.arrayBuffer()), contentType: probe.headers.get("content-type") };
}

/** A request body as bytes (and, for a form, its multipart content type). */
async function readBody(body, uploads) {
	if (!body) return { bytes: null };
	switch (body.kind) {
		case "text":
			return { bytes: enc.encode(String(body.text)) };
		case "b64":
			return { bytes: fromB64(String(body.data)) };
		case "upload":
			return { bytes: takeUpload(uploads, body.uid) };
		case "form":
			return formBody(body.fields, uploads);
		default:
			throw new HttpError(400, "this body type is not supported by the browser library");
	}
}

const headersOf = (msg) => Object.fromEntries(Object.entries(msg.headers ?? {}).map(([k, v]) => [k, String(v)]));

/** The request's headers, with the multipart content type (which carries the boundary) in place of a declared one. */
function requestHeaders(msg, contentType) {
	const h = headersOf(msg);
	if (contentType) {
		for (const k of Object.keys(h)) if (k.toLowerCase() === "content-type") delete h[k];
		h["Content-Type"] = contentType;
	}
	return h;
}

/** The request without its body, as the Rust side takes it. */
const metaOf = (http, path, query, headers) => JSON.stringify({ method: http, path, query, headers });

/** A response of the Rust core ({status, headers, body: number[]}) as a frame result. */
function fromCore(raw, http) {
	const res = JSON.parse(raw);
	return {
		status: res.status,
		headers: { ...res.headers, "X-Zotero-Version": ZOTERO_VERSION_HEADER },
		body: http === "HEAD" ? new Uint8Array() : Uint8Array.from(res.body ?? []),
	};
}

async function handleApi(msg, uploads) {
	const http = String(msg.http ?? "GET").toUpperCase();
	let url;
	try {
		url = new URL(String(msg.path ?? ""), "http://127.0.0.1");
	} catch {
		return json(400, { error: "malformed path" });
	}
	if (url.pathname !== "/api" && !url.pathname.startsWith("/api/")) return json(400, { error: "not an /api path" });
	if (url.pathname.split("/").some((s) => s === ".." || s === ".")) return json(400, { error: "malformed path" });
	if (API_REFUSED.test(url.pathname))
		return json(403, { error: "not available in the browser library", method: http, path: url.pathname });

	// /api/browser/*: what only the browser library has
	if (url.pathname === "/api/browser/state" && (http === "GET" || http === "HEAD")) {
		const res = json(200, libraryState());
		return http === "HEAD" ? { ...res, body: new Uint8Array() } : res;
	}
	if (url.pathname === "/api/browser/db" && (http === "GET" || http === "HEAD")) {
		const bytes = globalThis.js_sql_serialize(HANDLE);
		const body = http === "HEAD" ? new Uint8Array() : bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes ?? []);
		return {
			status: 200,
			headers: {
				"Content-Type": "application/x-sqlite3",
				"X-Zinc-Snapshot": "raw",
				"Cache-Control": "no-store",
				"X-Zotero-Version": ZOTERO_VERSION_HEADER,
			},
			body,
		};
	}
	if (url.pathname === "/api/browser/export") {
		// the whole library as one zip (library.sqlite plus storage/<KEY>/<file>)
		if (http !== "GET") return json(405, { error: "method not allowed" });
		const zip = wasm_browser_export(HANDLE, Date.now());
		return {
			status: 200,
			headers: { "Content-Type": "application/zip", "X-Zinc-Export": wasm_browser_export_summary(), "X-Zotero-Version": ZOTERO_VERSION_HEADER },
			body: zip,
		};
	}

	const read = http === "GET" || http === "HEAD" ? { bytes: null } : await readBody(msg.body, uploads);
	const headers = requestHeaders(msg, read.contentType);
	const query = Object.fromEntries(url.searchParams);
	const bytes = read.bytes ?? EMPTY;
	if (url.pathname.startsWith("/api/browser/"))
		// import of a data folder (/import/*) and emptying after the library moved into the app (/empty)
		return fromCore(wasm_browser_api(HANDLE, metaOf(http, url.pathname, query, headers), bytes, Date.now()), http);
	if (url.pathname === "/api/ui/selection" || url.pathname === "/api/ui/reveal") {
		// the collection the library tab has open is where the connector saves
		const ui = wasm_connector_request(HANDLE, metaOf(http, url.pathname, query, headers), bytes, Date.now());
		return ui == null ? json(404, { error: "not found" }) : fromCore(ui, http);
	}

	const raw = wasm_route_api(
		HANDLE,
		JSON.stringify({
			method: http,
			path: url.pathname,
			query,
			headers,
			body: read.bytes ? Array.from(read.bytes) : null,
		}),
	);
	return raw == null ? json(404, { error: "not found" }) : fromCore(raw, http);
}

/** A connector method: the saves, the save popup's session actions, ping and the rest, run by the Rust core over the library. */
async function handleConnector(msg, method, uploads) {
	const http = String(msg.http ?? "POST").toUpperCase();
	const read = http === "GET" || http === "HEAD" ? { bytes: null } : await readBody(msg.body, uploads);
	const query = Object.fromEntries(new URLSearchParams(String(msg.query ?? "").replace(/^\?/, "")));
	const raw = wasm_connector_request(
		HANDLE,
		metaOf(http === "GET" || http === "HEAD" ? http : "POST", `/connector/${method}`, query, requestHeaders(msg, read.contentType)),
		read.bytes ?? EMPTY,
		Date.now(),
	);
	return raw == null ? json(404, { error: "NOT_IMPLEMENTED", method }) : fromCore(raw, http);
}

async function handle(msg, uploads) {
	const method = String(msg.method ?? "");
	if (method === "api") return handleApi(msg, uploads);
	if (CONNECTOR.has(method)) return handleConnector(msg, method, uploads);
	// getTranslators, getTranslatorCode, revealInApp and unknown names
	return json(404, { error: "NOT_IMPLEMENTED", method });
}

let draining = false;
/** Index the files the connector saved, one per turn of the event loop, so a request that arrives meanwhile is answered between two files. */
async function drainExtractions() {
	if (draining) return;
	draining = true;
	try {
		await sleep(0);
		while (db && wasm_pending_extractions() > 0) {
			try {
				wasm_extract_next(HANDLE, Date.now());
				announceChanges();
			} catch (e) {
				console.warn("[zinc-db] full-text indexing failed:", e);
			}
			await sleep(0);
		}
	} finally {
		draining = false;
	}
}

// uploads (`up` frames) belong to the port that sent them: two tabs may both use uid "lib1"
const uploadsOf = new Map();
const portState = (p) => {
	let s = uploadsOf.get(p);
	if (!s) uploadsOf.set(p, (s = { done: new Map(), partial: new Map() }));
	return s;
};

let announced = 0;
/** After a request: rows changed since the last notice? (SQLite's total_changes() counts this connection's writes, which are all of them.) */
function announceChanges() {
	if (!db) return;
	const n = Number(db.selectValue("SELECT total_changes()"));
	if (n === announced) return;
	announced = n;
	post({ t: "changed", dataVersion: n });
}

async function serve(p, msg) {
	const reply = (id, status, headers, body) => {
		const n = Math.ceil(body.length / CHUNK);
		post({ p, m: { t: "res", id, status, headers, n } });
		for (let i = 0; i < n; i++) post({ p, m: { t: "rc", id, seq: i, data: toB64(body.subarray(i * CHUNK, (i + 1) * CHUNK)) } });
	};
	const st = portState(p);
	try {
		await ready;
		const r = await handle(msg, st.done);
		reply(msg.id, r.status, r.headers, r.body);
	} catch (e) {
		// the Rust core's errors arrive as thrown strings
		const message = e instanceof Error ? e.message : String(e);
		const status = e instanceof HttpError ? e.status : /busy|locked|not open yet|storage/i.test(message) ? 503 : 500;
		if (status === 500) console.error("[zinc-db] request failed:", e);
		const r = json(status, { error: message });
		reply(msg.id, r.status, r.headers, r.body);
	} finally {
		// whatever upload this request did not consume is not kept
		for (const uid of uploadIds(msg.body)) {
			st.done.delete(uid);
			st.partial.delete(uid);
		}
		try {
			announceChanges();
			// files saved by this request are indexed for full-text search after the answer went out
			if (db && wasm_pending_extractions() > 0) void drainExtractions();
		} catch {
			/* closing */
		}
	}
}

self.onmessage = (e) => {
	const { p, m, gone } = e.data ?? {};
	if (gone) {
		uploadsOf.delete(p);
		return;
	}
	switch (m?.t) {
		case "hello":
			post({ p, m: { t: "hello", id: m.id, version: "browser-0.2", db: `/opfs${LIBRARY}`, pid: 0, proto: 2 } });
			break;
		case "up": {
			const st = portState(p);
			const uid = String(m.uid);
			const list = st.partial.get(uid) ?? [];
			list.push(fromB64(String(m.data)));
			st.partial.set(uid, list);
			if (m.last) {
				const all = new Uint8Array(list.reduce((n, c) => n + c.length, 0));
				let at = 0;
				for (const c of list) {
					all.set(c, at);
					at += c.length;
				}
				st.done.set(uid, all);
				st.partial.delete(uid);
			}
			break;
		}
		case "drop":
			portState(p).done.delete(String(m.uid));
			portState(p).partial.delete(String(m.uid));
			break;
		case "req":
			void serve(p, m);
			break;
	}
};
