// SPDX-License-Identifier: MIT OR Apache-2.0
//
// Cross-layer Browser-WASM contract test: runs the real `ZincTransport` (extension/src/transport.ts)
// over the framed `zinc-db` protocol directly against the real compiled `zn-core-wasm` WebAssembly
// module (`wasm_migrate`, `wasm_route_api`, `wasm_connector_request`) backed by `bun:sqlite`.
//
// Unlike unit tests using `SimulatedHostPort`, there are NO mocked `/api/*` replies here: if
// `transport.ts` calls a route that `zn-core-wasm` does not actually mount, this test fails.

import { Database } from "bun:sqlite";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

import { decodeBase64, encodeBase64, encodeUtf8 } from "../src/protocol.ts";
import { ZincTransport } from "../src/transport.ts";
import { DEFAULT_SETTINGS, type ExtensionSettings, type PortLike } from "../src/types.ts";

const REPO_ROOT = resolve(import.meta.dir, "../..");

function resolveCoreWasmDir(): string | null {
	const candidates = [
		process.env.ZINC_CORE_WASM_DIR,
		join(REPO_ROOT, "gpui-rs/dist/extension/core-wasm"),
		join(REPO_ROOT, "extension/dist/library/core-wasm"),
	].filter((p): p is string => Boolean(p && p.trim().length > 0));

	for (const dir of candidates) {
		const abs = resolve(dir);
		if (existsSync(join(abs, "zn_core_wasm.js")) && existsSync(join(abs, "zn_core_wasm_bg.wasm"))) {
			return abs;
		}
	}
	return null;
}

interface CoreWasmExports {
	default: (input: { module_or_path: BufferSource }) => Promise<unknown>;
	wasm_migrate: (handle: number, dbPath: string) => string;
	wasm_route_api: (handle: number, reqJson: string) => string | undefined | null;
	wasm_connector_request: (
		handle: number,
		metaJson: string,
		body: Uint8Array,
		nowMs: number,
	) => string | undefined | null;
}

const CORE_WASM_DIR = resolveCoreWasmDir();
const REQUIRE_WASM = process.env.ZINC_REQUIRE_WASM_CONTRACT === "1";

if (REQUIRE_WASM && !CORE_WASM_DIR) {
	throw new Error(
		"ZINC_REQUIRE_WASM_CONTRACT=1 was set, but compiled zn-core-wasm (zn_core_wasm.js + zn_core_wasm_bg.wasm) was not found. " +
			"Set ZINC_CORE_WASM_DIR or run gpui-rs/scripts/build-wasm-app.sh --target extension.",
	);
}

/**
 * Mirrors `gpui-rs/crates/zn-gpui-web/extension/db-worker.js` using `bun:sqlite` so
 * `zn-core-wasm` executes real SQLite queries and real Rust routing inside Bun.
 */
class WasmDbWorkerHarness {
	private readonly handle = 1;
	private readonly db: Database;
	private readonly scratch = new Map<number, Database>();
	private readonly files = new Map<string, Uint8Array>();
	private readonly dirs = new Set<string>(["/"]);
	private readonly wasm: CoreWasmExports;
	private readonly savedGlobals: Record<string, unknown> = {};

	readonly recordedCalls: Array<{
		method: string;
		http: string;
		path?: string;
		status: number;
	}> = [];

	private constructor(wasm: CoreWasmExports) {
		this.wasm = wasm;
		this.db = new Database(":memory:");
		this.installShims();
		this.wasm.wasm_migrate(this.handle, "/zinc/library.sqlite");
	}

	static async create(coreWasmDir: string): Promise<WasmDbWorkerHarness> {
		const jsUrl = pathToFileURL(join(coreWasmDir, "zn_core_wasm.js")).href;
		const wasmBytes = readFileSync(join(coreWasmDir, "zn_core_wasm_bg.wasm"));
		const mod = (await import(jsUrl)) as CoreWasmExports;
		await mod.default({ module_or_path: wasmBytes });
		return new WasmDbWorkerHarness(mod);
	}

	private getDb(handle: number): Database {
		if (handle === this.handle) return this.db;
		const d = this.scratch.get(handle);
		if (!d) throw new Error(`Unknown SQLite handle: ${handle}`);
		return d;
	}

	private installShims(): void {
		const g = globalThis as Record<string, unknown>;
		const shimKeys = [
			"js_sql_query",
			"js_sql_exec",
			"js_sql_exec_batch",
			"js_sql_last_rowid",
			"js_sql_open_memory",
			"js_sql_open_image",
			"js_sql_close",
			"js_sql_serialize",
			"js_fs_read",
			"js_fs_write",
			"js_fs_exists",
			"js_fs_remove",
			"js_fs_mkdir",
			"js_fs_readdir",
			"js_fs_size",
		];
		for (const k of shimKeys) this.savedGlobals[k] = g[k];

		const encodeCell = (v: unknown): unknown => {
			if (v === null || v === undefined) return null;
			if (v instanceof Uint8Array) return { __blob__: Array.from(v) };
			if (typeof v === "bigint") return Number(v);
			return v;
		};

		const parseParams = (paramsJson: string): unknown[] => {
			if (!paramsJson || paramsJson === "[]") return [];
			const parsed = JSON.parse(paramsJson);
			if (!Array.isArray(parsed)) return [];
			return parsed.map((val) => {
				if (val === null || val === undefined) return null;
				if (Array.isArray(val)) return new Uint8Array(val);
				if (typeof val === "boolean") return val ? 1 : 0;
				return val;
			});
		};

		g.js_sql_query = (handle: number, sql: string, paramsJson: string): string => {
			const stmt = this.getDb(handle).query(sql);
			const params = parseParams(paramsJson);
			const rawRows = stmt.values(...(params as [])) as unknown[][];
			const names = stmt.columnNames;
			const rows = rawRows.map((vals) => ({
				cols: names.map((name, i) => [name, encodeCell(vals[i])]),
			}));
			return JSON.stringify(rows);
		};

		g.js_sql_exec = (handle: number, sql: string, paramsJson: string): number => {
			const conn = this.getDb(handle);
			const stmt = conn.query(sql);
			const params = parseParams(paramsJson);
			const info = stmt.run(...(params as [])) as { changes?: number } | undefined;
			return Number(info?.changes ?? 0);
		};

		g.js_sql_exec_batch = (handle: number, sql: string): string => {
			this.getDb(handle).exec(sql);
			return '{"ok":true}';
		};

		g.js_sql_last_rowid = (handle: number): bigint => {
			const row = this.getDb(handle).query("SELECT last_insert_rowid() AS id").get() as
				| { id: number | bigint }
				| null;
			return BigInt(row?.id ?? 0);
		};

		g.js_sql_open_memory = (handle: number): void => {
			this.scratch.set(handle, new Database(":memory:"));
		};
		g.js_sql_open_image = (_handle: number, _path: string): void => {
			throw new Error("js_sql_open_image not used in contract test");
		};
		g.js_sql_close = (handle: number): void => {
			this.scratch.get(handle)?.close();
			this.scratch.delete(handle);
		};
		g.js_sql_serialize = (handle: number): Uint8Array => this.getDb(handle).serialize();

		const norm = (p: string) => "/" + p.replace(/\\/g, "/").replace(/^\/+|\/+$/g, "");
		g.js_fs_read = (p: string): Uint8Array => {
			const b = this.files.get(norm(p).toLowerCase());
			if (!b) throw new Error(`ENOENT: ${p}`);
			return b;
		};
		g.js_fs_write = (p: string, data: Uint8Array): void => {
			this.files.set(norm(p).toLowerCase(), new Uint8Array(data));
		};
		g.js_fs_exists = (p: string): boolean => {
			const k = norm(p).toLowerCase();
			return this.files.has(k) || this.dirs.has(k);
		};
		g.js_fs_remove = (p: string): void => {
			const k = norm(p).toLowerCase();
			this.files.delete(k);
			this.dirs.delete(k);
		};
		g.js_fs_mkdir = (p: string): void => {
			this.dirs.add(norm(p).toLowerCase());
		};
		g.js_fs_readdir = (_p: string): string => "[]";
		g.js_fs_size = (p: string): number => this.files.get(norm(p).toLowerCase())?.byteLength ?? 0;
	}

	dispose(): void {
		for (const d of this.scratch.values()) d.close();
		this.scratch.clear();
		this.db.close();
		const g = globalThis as Record<string, unknown>;
		for (const [k, v] of Object.entries(this.savedGlobals)) {
			if (v === undefined) delete g[k];
			else g[k] = v;
		}
	}

	/** Creates a `PortLike` backed directly by `wasm_route_api` & `wasm_connector_request`. */
	createPort(): PortLike {
		const messageListeners = new Set<(message: unknown, port: PortLike) => void>();
		const disconnectListeners = new Set<(port: PortLike) => void>();
		const uploads = new Map<string, Uint8Array[]>();
		let disconnected = false;

		const port: PortLike = {
			name: "zinc-db",
			onMessage: {
				addListener: (cb) => messageListeners.add(cb),
				removeListener: (cb) => messageListeners.delete(cb),
			},
			onDisconnect: {
				addListener: (cb) => disconnectListeners.add(cb),
				removeListener: (cb) => disconnectListeners.delete(cb),
			},
			disconnect: () => {
				if (disconnected) return;
				disconnected = true;
				for (const cb of disconnectListeners) cb(port);
			},
			postMessage: (raw: unknown) => {
				if (disconnected) throw new Error("port disconnected");
				const msg = raw as Record<string, unknown>;
				const emit = (frame: unknown) => {
					queueMicrotask(() => {
						if (disconnected) return;
						for (const cb of messageListeners) cb(frame, port);
					});
				};

				if (msg.t === "hello") {
					emit({
						t: "hello",
						id: msg.id,
						version: "browser-0.2",
						db: "/opfs/zinc/library.sqlite",
						pid: 0,
						proto: 2,
					});
					return;
				}

				if (msg.t === "up") {
					const uid = String(msg.uid);
					const list = uploads.get(uid) ?? [];
					list[Number(msg.seq)] = decodeBase64(String(msg.data));
					uploads.set(uid, list);
					return;
				}

				if (msg.t === "req") {
					const method = String(msg.method ?? "");
					const http = String(msg.http ?? "GET").toUpperCase();
					const rawHeaders = (msg.headers ?? {}) as Record<string, string>;
					const bodyObj = msg.body as
						| { kind: "text"; text: string }
						| { kind: "b64"; data: string }
						| { kind: "upload"; uid: string }
						| undefined;

					let bodyBytes: Uint8Array | null = null;
					if (bodyObj?.kind === "text") {
						bodyBytes = encodeUtf8(bodyObj.text);
					} else if (bodyObj?.kind === "b64") {
						bodyBytes = decodeBase64(bodyObj.data);
					} else if (bodyObj?.kind === "upload") {
						const parts = uploads.get(bodyObj.uid) ?? [];
						uploads.delete(bodyObj.uid);
						const total = parts.reduce((n, p) => n + p.byteLength, 0);
						bodyBytes = new Uint8Array(total);
						let at = 0;
						for (const p of parts) {
							bodyBytes.set(p, at);
							at += p.byteLength;
						}
					}

					let status = 404;
					let resHeaders: Record<string, string> = { "Content-Type": "application/json" };
					let resBody = encodeUtf8(JSON.stringify({ error: "not found" }));

					if (method === "api") {
						const url = new URL(String(msg.path ?? ""), "http://127.0.0.1");
						const rawRes = this.wasm.wasm_route_api(
							this.handle,
							JSON.stringify({
								method: http,
								path: url.pathname,
								query: Object.fromEntries(url.searchParams),
								headers: rawHeaders,
								body: bodyBytes ? Array.from(bodyBytes) : null,
							}),
						);
						if (rawRes != null) {
							const parsed = JSON.parse(rawRes) as {
								status: number;
								headers: Record<string, string>;
								body: number[];
							};
							status = parsed.status;
							resHeaders = parsed.headers;
							resBody = Uint8Array.from(parsed.body ?? []);
						}
					} else {
						const rawRes = this.wasm.wasm_connector_request(
							this.handle,
							JSON.stringify({
								method: http === "GET" || http === "HEAD" ? http : "POST",
								path: `/connector/${method}`,
								query: Object.fromEntries(
									new URLSearchParams(String(msg.query ?? "").replace(/^\?/, "")),
								),
								headers: rawHeaders,
							}),
							bodyBytes ?? new Uint8Array(),
							Date.now(),
						);
						if (rawRes != null) {
							const parsed = JSON.parse(rawRes) as {
								status: number;
								headers: Record<string, string>;
								body: number[];
							};
							status = parsed.status;
							resHeaders = parsed.headers;
							resBody = Uint8Array.from(parsed.body ?? []);
						}
					}

					this.recordedCalls.push({
						method,
						http,
						path: typeof msg.path === "string" ? msg.path : undefined,
						status,
					});

					emit({
						t: "res",
						id: msg.id,
						status,
						headers: resHeaders,
						n: resBody.byteLength > 0 ? 1 : 0,
					});
					if (resBody.byteLength > 0) {
						emit({ t: "rc", id: msg.id, seq: 0, data: encodeBase64(resBody) });
					}
				}
			},
		};

		return port;
	}

	/** Query saved item directly from the SQLite DB to verify persistence. */
	getItemDataByKey(key: string): Record<string, unknown> {
		const row = this.db
			.query("SELECT item_type, data FROM items WHERE key = ?")
			.get(key) as { item_type: string; data: string } | null;
		if (!row) throw new Error(`Item ${key} not found in SQLite`);
		const data = JSON.parse(row.data) as Record<string, unknown>;
		data.itemType = row.item_type;
		return data;
	}

	getItemTags(key: string): string[] {
		const rows = this.db
			.query("SELECT tag FROM item_tags WHERE item_key = ? ORDER BY tag")
			.all(key) as Array<{ tag: string }>;
		return rows.map((r) => r.tag);
	}
}

const describeContract = CORE_WASM_DIR ? describe : describe.skip;

describeContract("Browser-WASM contract: ZincTransport <-> real zn-core-wasm", () => {
	let harness: WasmDbWorkerHarness;
	let transport: ZincTransport;
	const browserSettings: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "browser" };

	beforeAll(async () => {
		harness = await WasmDbWorkerHarness.create(CORE_WASM_DIR!);
		transport = new ZincTransport({
			ensureBrowserDb: async () => {},
			connectBrowserDb: () => harness.createPort(),
		});
	});

	afterAll(() => {
		transport?.dispose();
		harness?.dispose();
	});

	test("lists collections and saves BBC News, Wikipedia, The Lancet, and bare PDFs through real wasm_route_api without 404 fallback", async () => {
		// 1. Collections endpoint works against real WASM SQLite
		const initialCols = await transport.listCollections(browserSettings);
		expect(initialCols.mode).toBe("browser");
		expect(initialCols.error).toBeUndefined();
		expect(initialCols.collections).toEqual([]);

		// 2. BBC News (JSON-LD NewsArticle + OpenGraph + user tags)
		const bbc = await transport.savePage(
			browserSettings,
			{
				url: "https://www.bbc.co.uk/news/articles/c1234567890o",
				title: "Breakthrough in battery storage - BBC News",
				isPdf: false,
				html: `<!DOCTYPE html><html><head>
					<title>Breakthrough in battery storage - BBC News</title>
					<meta property="og:site_name" content="BBC News">
					<script type="application/ld+json">{
						"@context": "https://schema.org",
						"@type": "NewsArticle",
						"headline": "Breakthrough in battery storage",
						"author": [{"@type": "Person", "name": "Jane Reporter"}],
						"datePublished": "2026-11-15T09:30:00Z",
						"publisher": {"@type": "Organization", "name": "BBC News"},
						"description": "Engineers announce a new solid-state grid battery."
					}</script>
				</head><body><article><h1>Breakthrough in battery storage</h1></article></body></html>`,
			},
			{ tags: ["energy", "news"] },
		);
		expect(bbc.ok).toBe(true);
		if (!bbc.ok) throw new Error(bbc.error);
		expect(bbc.mode).toBe("browser");
		expect(bbc.itemType).toBe("newspaperArticle");
		expect(bbc.title).toBe("Breakthrough in battery storage");
		const bbcRow = harness.getItemDataByKey(bbc.key);
		expect(bbcRow.itemType).toBe("newspaperArticle");
		expect(bbcRow.publicationTitle).toBe("BBC News");
		expect(harness.getItemTags(bbc.key)).toEqual(["energy", "news"]);

		// 3. Wikipedia (encyclopediaArticle)
		const wiki = await transport.savePage(browserSettings, {
			url: "https://en.wikipedia.org/wiki/Mitochondrion",
			title: "Mitochondrion - Wikipedia",
			isPdf: false,
			html: `<!DOCTYPE html><html><head>
				<title>Mitochondrion - Wikipedia</title>
				<link rel="canonical" href="https://en.wikipedia.org/wiki/Mitochondrion">
				<meta property="og:title" content="Mitochondrion">
			</head><body><h1 id="firstHeading">Mitochondrion</h1></body></html>`,
		});
		expect(wiki.ok).toBe(true);
		if (!wiki.ok) throw new Error(wiki.error);
		expect(wiki.itemType).toBe("encyclopediaArticle");
		expect(wiki.title).toBe("Mitochondrion");

		// 4. The Lancet (Highwire Press citation_* + pdfUrl)
		const lancetHtml = `<!DOCTYPE html><html><head>
			<title>Global health outcomes - The Lancet</title>
			<meta name="citation_title" content="Global health outcomes in 2026">
			<meta name="citation_author" content="Smith, Alice">
			<meta name="citation_author" content="Patel, Raj">
			<meta name="citation_journal_title" content="The Lancet">
			<meta name="citation_publication_date" content="2026/05/10">
			<meta name="citation_volume" content="407">
			<meta name="citation_issue" content="10540">
			<meta name="citation_firstpage" content="1200">
			<meta name="citation_lastpage" content="1212">
			<meta name="citation_doi" content="10.1016/S0140-6736(26)00123-4">
			<meta name="citation_pdf_url" content="https://www.thelancet.com/pdfs/journals/lancet/PIIS0140-6736(26)00123-4.pdf">
		</head><body></body></html>`;
		const lancet = await transport.savePage(browserSettings, {
			url: "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00123-4/fulltext",
			title: "Global health outcomes - The Lancet",
			isPdf: false,
			html: lancetHtml,
		});
		expect(lancet.ok).toBe(true);
		if (!lancet.ok) throw new Error(lancet.error);
		expect(lancet.itemType).toBe("journalArticle");
		expect(lancet.title).toBe("Global health outcomes in 2026");
		expect(lancet.pdfUrl).toBe(
			"https://www.thelancet.com/pdfs/journals/lancet/PIIS0140-6736(26)00123-4.pdf",
		);
		const lancetRow = harness.getItemDataByKey(lancet.key);
		expect(lancetRow.publicationTitle).toBe("The Lancet");
		expect(lancetRow.DOI).toBe("10.1016/s0140-6736(26)00123-4");
		expect(lancetRow.volume).toBe("407");
		expect(lancetRow.pages).toBe("1200-1212");

		// 5. Deduplication on re-saving the same Lancet article
		const dup = await transport.savePage(browserSettings, {
			url: "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00123-4/fulltext",
			title: "Global health outcomes - The Lancet",
			isPdf: false,
			html: lancetHtml,
		});
		expect(dup.ok).toBe(true);
		if (!dup.ok) throw new Error(dup.error);
		expect(dup.duplicate).toBe(true);
		expect(dup.key).toBe(lancet.key);

		// 6. Bare PDF tab (no html) succeeds cleanly without 404
		const pdf = await transport.savePage(browserSettings, {
			url: "https://example.org/paper.pdf",
			title: "Sample Paper PDF",
			isPdf: true,
			pdfUrl: "https://example.org/paper.pdf",
		});
		expect(pdf.ok).toBe(true);
		if (!pdf.ok) throw new Error(pdf.error);
		expect(pdf.title).toBe("Sample Paper PDF");
		expect(pdf.pdfUrl).toBe("https://example.org/paper.pdf");

		// 7. Contract assertion: ZERO /api/add/url 404s and ZERO fallback calls to saveItems
		const addUrlCalls = harness.recordedCalls.filter(
			(c) => c.method === "api" && c.path === "/api/add/url",
		);
		expect(addUrlCalls.length).toBe(5);
		expect(addUrlCalls.every((c) => c.status === 200 || c.status === 201)).toBe(true);
		expect(harness.recordedCalls.some((c) => c.method === "saveItems")).toBe(false);
	});

	test("saveIdentifier returns structured 501 error from zn-core-wasm without 404 fallback chain", async () => {
		const beforeCount = harness.recordedCalls.length;
		const res = await transport.saveIdentifier(browserSettings, "10.1038/s41586-020-2649-2");
		expect(res).toEqual({
			ok: false,
			mode: "browser",
			error: "Identifier lookup requires Zinc Desktop or online access",
		});

		const calls = harness.recordedCalls.slice(beforeCount);
		expect(calls).toHaveLength(1);
		expect(calls[0]).toMatchObject({
			method: "api",
			http: "POST",
			path: "/api/add/identifier",
			status: 501,
		});
	});
});
