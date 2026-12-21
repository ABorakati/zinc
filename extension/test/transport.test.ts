// SPDX-License-Identifier: Apache-2.0

import { describe, expect, test } from "bun:test";
import { decodeBase64, decodeUtf8, encodeBase64, encodeUtf8 } from "../src/protocol.ts";
import { ZincTransport, extractFallbackItemFromHtml } from "../src/transport.ts";
import { DEFAULT_SETTINGS, type ExtensionSettings, type PortLike } from "../src/types.ts";

type ApiHandler = (req: {
	method: string;
	http: string;
	path?: string;
	body: unknown;
}) => { status: number; body: unknown };

class SimulatedHostPort implements PortLike {
	readonly name: string;
	disconnected = false;
	readonly calls: Array<{ method: string; http: string; path?: string; body: unknown }> = [];
	private messageListeners = new Set<(message: unknown, port: PortLike) => void>();
	private disconnectListeners = new Set<(port: PortLike) => void>();
	private readonly uploads = new Map<string, Uint8Array[]>();
	private readonly version: string;
	private readonly handler: ApiHandler;

	constructor(name: string, version: string, handler: ApiHandler) {
		this.name = name;
		this.version = version;
		this.handler = handler;
	}

	onMessage = {
		addListener: (cb: (message: unknown, port: PortLike) => void) => {
			this.messageListeners.add(cb);
		},
		removeListener: (cb: (message: unknown, port: PortLike) => void) => {
			this.messageListeners.delete(cb);
		},
	};

	onDisconnect = {
		addListener: (cb: (port: PortLike) => void) => {
			this.disconnectListeners.add(cb);
		},
		removeListener: (cb: (port: PortLike) => void) => {
			this.disconnectListeners.delete(cb);
		},
	};

	postMessage(raw: unknown): void {
		if (this.disconnected) throw new Error("port disconnected");
		const msg = raw as Record<string, unknown>;

		if (msg.t === "hello") {
			queueMicrotask(() => {
				if (this.disconnected) return;
				this.emit({
					t: "hello",
					id: msg.id,
					version: this.version,
					db: "/mock/library.sqlite",
					pid: 0,
					proto: 2,
				});
			});
			return;
		}

		if (msg.t === "up") {
			const uid = String(msg.uid);
			const list = this.uploads.get(uid) ?? [];
			list[Number(msg.seq)] = decodeBase64(String(msg.data));
			this.uploads.set(uid, list);
			return;
		}

		if (msg.t === "req") {
			let parsedBody: unknown = undefined;
			const body = msg.body as
				| { kind: "text"; text: string }
				| { kind: "b64"; data: string }
				| { kind: "upload"; uid: string }
				| undefined;

			if (body?.kind === "text") {
				parsedBody = JSON.parse(body.text);
			} else if (body?.kind === "upload") {
				const parts = this.uploads.get(body.uid) ?? [];
				const total = parts.reduce((n, p) => n + p.byteLength, 0);
				const merged = new Uint8Array(total);
				let offset = 0;
				for (const p of parts) {
					merged.set(p, offset);
					offset += p.byteLength;
				}
				parsedBody = JSON.parse(decodeUtf8(merged));
			}

			const call = {
				method: String(msg.method ?? ""),
				http: String(msg.http ?? "GET"),
				path: typeof msg.path === "string" ? msg.path : undefined,
				body: parsedBody,
			};
			this.calls.push(call);

			const reply = this.handler(call);
			const bytes =
				reply.body === null || reply.body === undefined
					? new Uint8Array(0)
					: encodeUtf8(JSON.stringify(reply.body));

			queueMicrotask(() => {
				if (this.disconnected) return;
				this.emit({
					t: "res",
					id: msg.id,
					status: reply.status,
					headers: { "Content-Type": "application/json" },
					n: bytes.byteLength > 0 ? 1 : 0,
				});
				if (bytes.byteLength > 0) {
					this.emit({
						t: "rc",
						id: msg.id,
						seq: 0,
						data: encodeBase64(bytes),
					});
				}
			});
		}
	}

	disconnect(): void {
		this.disconnected = true;
	}

	simulateCrash(): void {
		this.disconnected = true;
		for (const cb of [...this.disconnectListeners]) cb(this);
	}

	private emit(message: unknown): void {
		for (const cb of [...this.messageListeners]) cb(message, this);
	}
}

function makeDisconnectedPort(name = "dead"): PortLike {
	const port = new SimulatedHostPort(name, "0.0.0", () => ({ status: 500, body: {} }));
	port.postMessage = () => {
		queueMicrotask(() => port.simulateCrash());
	};
	return port;
}

function jsonResponse(body: unknown, status = 200): Response {
	return new Response(JSON.stringify(body), {
		status,
		headers: { "Content-Type": "application/json" },
	});
}

describe("ZincTransport 3-tier waterfall", () => {
	test("Tier 1 (Desktop HTTP): probes /connector/ping after /api/health 404, lists collections, saves URL & identifier", async () => {
		const requests: Array<{ url: string; method: string; body?: unknown }> = [];

		// Mirrors real Desktop `connector_server.rs`: /api/health is not mounted (404),
		// health probes succeed via /connector/ping (200), /api/add/url returns 201 on insert,
		// and /api/add/identifier returns 200 with { added, existing, failed }.
		const mockFetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = typeof input === "string" ? input : input.toString();
			const method = init?.method ?? "GET";
			const body = typeof init?.body === "string" ? JSON.parse(init.body) : undefined;
			requests.push({ url, method, body });

			if (url.endsWith("/api/health")) {
				return jsonResponse({ error: "not found", path: "/api/health" }, 404);
			}
			if (url.endsWith("/connector/ping")) {
				return jsonResponse({ zinc: true, version: "0.4.2", gpui: true }, 200);
			}
			if (url.endsWith("/api/collections")) {
				return jsonResponse([
					{ key: "COL1", name: "Cardiology", parentKey: null, itemCount: 12 },
					{ key: "COL2", name: "Meta-Analyses", parentKey: "COL1", itemCount: 3 },
				]);
			}
			if (url.endsWith("/api/add/url")) {
				return jsonResponse(
					{
						item: {
							data: { key: "ITEM9999", title: "Transplant Outcomes 2026" },
						},
					},
					201,
				);
			}
			if (url.endsWith("/api/items/ITEM9999/tags")) {
				return jsonResponse({ ok: true }, 200);
			}
			if (url.endsWith("/api/add/identifier")) {
				return jsonResponse(
					{
						added: [{ data: { key: "DOI12345", title: "Attention Is All You Need" } }],
						existing: [],
						failed: [],
					},
					200,
				);
			}
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;

		const transport = new ZincTransport({ fetch: mockFetch });
		const settings: ExtensionSettings = { ...DEFAULT_SETTINGS, desktopPort: 23120 };

		const cols = await transport.listCollections(settings);
		expect(cols.mode).toBe("desktop");
		expect(cols.desktopVersion).toBe("0.4.2");
		expect(cols.collections).toHaveLength(2);
		expect(cols.collections[1]!.parentKey).toBe("COL1");
		expect(requests.some((r) => r.url.endsWith("/api/health"))).toBe(true);
		expect(requests.some((r) => r.url.endsWith("/connector/ping"))).toBe(true);

		const saved = await transport.savePage(
			settings,
			{
				url: "https://journal.example/paper",
				title: "Fallback Title",
				html: "<html><head><title>Paper</title></head></html>",
				isPdf: false,
			},
			{ collectionKey: "COL1", tags: ["surgery", "review"] },
		);
		expect(saved).toEqual({
			ok: true,
			key: "ITEM9999",
			title: "Transplant Outcomes 2026",
			duplicate: undefined,
			mode: "desktop",
		});

		const addUrlCall = requests.find((r) => r.url.endsWith("/api/add/url"));
		expect(addUrlCall?.body).toEqual({
			url: "https://journal.example/paper",
			title: "Fallback Title",
			html: "<html><head><title>Paper</title></head></html>",
			collectionKey: "COL1",
			tags: ["surgery", "review"],
			enrich: true,
			// Auto-attach is on by default; Desktop resolves an open-access PDF when no URL is known.
			attachPdf: true,
		});

		const idSaved = await transport.saveIdentifier(settings, "10.1000/xyz123", {
			collectionKey: "COL2",
		});
		expect(idSaved).toEqual({
			ok: true,
			key: "DOI12345",
			title: "Attention Is All You Need",
			mode: "desktop",
		});
		expect(requests.some((r) => r.url.endsWith("/api/add/identifier"))).toBe(true);
		expect(requests.some((r) => r.url.endsWith("/api/add/identifiers"))).toBe(false);
	});

	test("Tier 1 (proxy / future server): accepts /api/health 200 without hitting /connector/ping", async () => {
		const hitPaths: string[] = [];
		const mockFetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			const path = new URL(url).pathname;
			hitPaths.push(path);
			if (path === "/api/health") return jsonResponse({ ok: true, version: "0.5.0" }, 200);
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;

		const transport = new ZincTransport({ fetch: mockFetch });
		const probe = await transport.probe(DEFAULT_SETTINGS);
		expect(probe).toEqual({ mode: "desktop", desktopVersion: "0.5.0" });
		expect(hitPaths).toEqual(["/api/health"]);
	});

	test("Tier 2 (Native Messaging Host): falls back when Desktop HTTP is unreachable", async () => {
		const failingFetch = (async () => {
			throw new TypeError("fetch failed: ECONNREFUSED");
		}) as unknown as typeof fetch;

		let connectedHost = "";
		const nativePort = new SimulatedHostPort("native", "host-0.1.0", (req) => {
			if (req.method === "api" && req.http === "GET" && req.path === "/api/collections") {
				return { status: 200, body: [{ key: "NAT1", name: "Offline Reads" }] };
			}
			if (req.method === "api" && req.http === "POST" && req.path === "/api/add/url") {
				return {
					status: 200,
					body: { existingKey: "EXIST777", title: "Already Saved Paper" },
				};
			}
			return { status: 404, body: { error: "not found" } };
		});

		const transport = new ZincTransport({
			fetch: failingFetch,
			connectNative: (hostName) => {
				connectedHost = hostName;
				return nativePort;
			},
			ensureBrowserDb: async () => {
				throw new Error("should not reach browser tier");
			},
		});

		const cols = await transport.listCollections(DEFAULT_SETTINGS);
		expect(connectedHost).toBe("org.zinc.connector_host");
		expect(cols.mode).toBe("native");
		expect(cols.collections).toEqual([
			{ key: "NAT1", name: "Offline Reads", parentKey: null, itemCount: undefined, libraryId: undefined },
		]);

		const saved = await transport.savePage(DEFAULT_SETTINGS, {
			url: "https://example.org/dup",
			title: "Dup",
			html: "<html></html>",
			isPdf: false,
		});
		expect(saved).toEqual({
			ok: true,
			key: "EXIST777",
			title: "Already Saved Paper",
			duplicate: true,
			mode: "native",
		});

		transport.dispose();
	});

	test("Tier 3 (Browser WASM Library): ensures offscreen doc and connects zinc-db when Desktop & Native fail", async () => {
		const failingFetch = (async () => {
			throw new Error("connection refused");
		}) as unknown as typeof fetch;

		let ensuredCount = 0;
		const makeBrowserPort = () =>
			new SimulatedHostPort("zinc-db", "browser-0.2", (req) => {
				if (req.method === "api" && req.http === "GET" && req.path === "/api/collections") {
					return { status: 200, body: [{ key: "BRW1", name: "Browser Library" }] };
				}
				if (req.method === "api" && req.http === "POST" && req.path === "/api/add/url") {
					return {
						status: 201,
						body: {
							item: {
								data: {
									key: "WASM42",
									itemType: "journalArticle",
									title: "Saved In Browser",
								},
							},
						},
					};
				}
				return { status: 404, body: { error: "not found" } };
			});

		let activePort = makeBrowserPort();
		const transport = new ZincTransport({
			fetch: failingFetch,
			connectNative: () => makeDisconnectedPort("native"),
			ensureBrowserDb: async () => {
				ensuredCount++;
			},
			connectBrowserDb: () => {
				activePort = makeBrowserPort();
				return activePort;
			},
		});

		const cols = await transport.listCollections(DEFAULT_SETTINGS);
		expect(ensuredCount).toBe(1);
		expect(cols.mode).toBe("browser");
		expect(cols.collections[0]!.name).toBe("Browser Library");

		const saved = await transport.savePage(DEFAULT_SETTINGS, {
			url: "https://arxiv.org/abs/2501.00001",
			title: "ArXiv Preprint",
			html: "<html><head><meta name=\"citation_title\" content=\"Saved In Browser\"></head></html>",
			isPdf: false,
		});
		expect(saved).toEqual({
			ok: true,
			key: "WASM42",
			title: "Saved In Browser",
			itemType: "journalArticle",
			duplicate: undefined,
			mode: "browser",
		});
		const addUrlCall = activePort.calls.find(
			(c) => c.method === "api" && c.path === "/api/add/url",
		);
		expect(addUrlCall?.body).toMatchObject({
			url: "https://arxiv.org/abs/2501.00001",
			title: "ArXiv Preprint",
			html: "<html><head><meta name=\"citation_title\" content=\"Saved In Browser\"></head></html>",
		});

		// Simulate offscreen eviction on the SAME transport -> next call must re-ensure offscreen & reconnect
		activePort.simulateCrash();
		const colsAfter = await transport.listCollections(DEFAULT_SETTINGS);
		expect(colsAfter.mode).toBe("browser");
		expect(ensuredCount).toBe(2);

		transport.dispose();
	});

	test("Browser WASM Library falls back to saveItems with parsed HTML metadata when /api/add/url returns 404", async () => {
		let savedPayload: Record<string, unknown> | undefined;
		const browserPort = new SimulatedHostPort("zinc-db", "browser-0.2", (req) => {
			if (req.method === "api" && req.path === "/api/add/url") {
				return { status: 404, body: { error: "not found" } };
			}
			if (req.method === "saveItems") {
				const body = req.body as { items?: Array<Record<string, unknown>> };
				savedPayload = body.items?.[0];
				return { status: 201, body: {} };
			}
			if (req.method === "sessionItems") {
				return {
					status: 200,
					body: {
						items: [
							{
								data: {
									key: "FALLBACK1",
									itemType: savedPayload?.itemType ?? "webpage",
									title: savedPayload?.title ?? "Saved via saveItems",
								},
							},
						],
					},
				};
			}
			return { status: 200, body: {} };
		});

		const transport = new ZincTransport({
			ensureBrowserDb: async () => { },
			connectBrowserDb: () => browserPort,
		});

		const settings: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "browser" };
		const saved = await transport.savePage(
			settings,
			{
				url: "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00123-4/fulltext",
				title: "The Lancet fallback",
				html: `<!DOCTYPE html><html><head>
					<meta name="citation_title" content="Global health outcomes in 2026">
					<meta name="citation_author" content="Smith, Alice">
					<meta name="citation_journal_title" content="The Lancet">
					<meta name="citation_doi" content="10.1016/S0140-6736(26)00123-4">
				</head></html>`,
				isPdf: false,
			},
			{ tags: ["medicine"] },
		);
		expect(saved).toEqual({
			ok: true,
			key: "FALLBACK1",
			title: "Global health outcomes in 2026",
			itemType: "journalArticle",
			mode: "browser",
		});
		expect(savedPayload).toMatchObject({
			itemType: "journalArticle",
			title: "Global health outcomes in 2026",
			publicationTitle: "The Lancet",
			DOI: "10.1016/S0140-6736(26)00123-4",
			tags: [{ tag: "medicine" }],
		});
		expect(savedPayload?.creators).toEqual([
			{ creatorType: "author", firstName: "Alice", lastName: "Smith" },
		]);
		transport.dispose();
	});

	test("respects explicit settings.mode and reports offline when forced tier fails", async () => {
		let nativeCalled = false;
		let browserCalled = false;

		const transport = new ZincTransport({
			fetch: (async () => {
				throw new Error("ECONNREFUSED");
			}) as unknown as typeof fetch,
			connectNative: () => {
				nativeCalled = true;
				return makeDisconnectedPort("native");
			},
			ensureBrowserDb: async () => {
				browserCalled = true;
			},
			connectBrowserDb: () => makeDisconnectedPort("zinc-db"),
		});

		const res = await transport.probe({ ...DEFAULT_SETTINGS, mode: "desktop" });
		expect(res.mode).toBe("offline");
		expect(nativeCalled).toBe(false);
		expect(browserCalled).toBe(false);

		const allOffline = await transport.savePage(DEFAULT_SETTINGS, {
			url: "https://example.org",
			title: "Example",
			isPdf: false,
		});
		expect(allOffline.ok).toBe(false);
		expect(allOffline.mode).toBe("offline");
	});

	test("enforces fast 800ms desktop health timeout before falling back", async () => {
		const hangingFetch = (async (_input: string | URL | Request, init?: RequestInit) => {
			return await new Promise<Response>((_resolve, reject) => {
				init?.signal?.addEventListener("abort", () => {
					const err = new Error("The operation was aborted");
					err.name = "AbortError";
					reject(err);
				});
			});
		}) as typeof fetch;

		const nativePort = new SimulatedHostPort("native", "host-0.1.0", () => ({
			status: 200,
			body: [],
		}));

		const transport = new ZincTransport({
			fetch: hangingFetch,
			desktopHealthTimeoutMs: 60,
			connectNative: () => nativePort,
		});

		const started = Date.now();
		const probe = await transport.probe(DEFAULT_SETTINGS);
		const elapsed = Date.now() - started;

		expect(probe.mode).toBe("native");
		expect(elapsed).toBeLessThan(500);
		transport.dispose();
	});

	test("handles Desktop HTTP error statuses, plain-text errors, snake_case collections, and canonical/PDF flags", async () => {
		const seenBodies: Record<string, unknown> = {};
		let tagCallCount = 0;

		const mockFetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = typeof input === "string" ? input : input.toString();
			const path = new URL(url).pathname;
			if (typeof init?.body === "string") {
				seenBodies[path] = JSON.parse(init.body);
			}
			if (path === "/api/health") {
				return jsonResponse({ error: "not found", path }, 404);
			}
			if (path === "/connector/ping") {
				return jsonResponse({ zinc: true, version: "0.8.0", gpui: true }, 200);
			}
			if (path === "/api/collections") {
				return jsonResponse({
					collections: [
						{ key: "C1", name: "Wrapped", parent_key: null, item_count: 5, library_id: 1 },
						{ key: "C2", name: "", parent_key: "C1" },
						{ name: "Missing Key" },
					],
				});
			}
			if (path === "/api/add/url") {
				return jsonResponse({ item: { key: "K1", title: "Saved" }, tagsApplied: true }, 201);
			}
			if (path.endsWith("/tags")) {
				tagCallCount++;
				return jsonResponse({ ok: true });
			}
			return new Response("Internal failure", { status: 500 });
		}) as typeof fetch;

		const transport = new ZincTransport({ fetch: mockFetch });
		const settings: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "desktop" };

		const cols = await transport.listCollections(settings);
		expect(cols.collections).toEqual([
			{ key: "C1", name: "Wrapped", parentKey: null, itemCount: 5, libraryId: 1 },
			{ key: "C2", name: "C2", parentKey: "C1", itemCount: undefined, libraryId: undefined },
		]);

		// canonicalUrl overrides url, includePdf: false omits pdfUrl, tagsApplied: true skips extra tag POST
		const saved = await transport.savePage(
			settings,
			{
				url: "https://example.org/raw?utm=1",
				canonicalUrl: "https://example.org/canonical",
				title: "Paper",
				isPdf: false,
				pdfUrl: "https://example.org/paper.pdf",
			},
			{ tags: ["a", "a", " b "], includePdf: false },
		);
		expect(saved).toEqual({ ok: true, key: "K1", title: "Saved", duplicate: undefined, mode: "desktop" });
		expect(seenBodies["/api/add/url"]).toEqual({
			url: "https://example.org/canonical",
			title: "Paper",
			tags: ["a", "b"],
			enrich: true,
		});
		expect(tagCallCount).toBe(0);

		// Plain-text HTTP 500 error propagation
		const idErr = await transport.saveIdentifier(settings, "10.1000/err");
		expect(idErr).toEqual({ ok: false, mode: "desktop", error: "Internal failure" });
	});

	test("saveIdentifier validates blank input, handles legacy 404 fallback routes, existing[], and failed[]", async () => {
		const hitPaths: string[] = [];
		let mode: "legacy-identifiers" | "legacy-add" | "existing" | "failed" = "legacy-identifiers";

		const mockFetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			const path = new URL(url).pathname;
			hitPaths.push(path);
			if (path === "/api/health") return jsonResponse({ error: "not found", path }, 404);
			if (path === "/connector/ping") return jsonResponse({ zinc: true, version: "0.8.0", gpui: true }, 200);
			if (mode === "legacy-identifiers") {
				if (path === "/api/add/identifier") {
					return jsonResponse({ error: "not found" }, 404);
				}
				if (path === "/api/add/identifiers") {
					return jsonResponse(
						{
							added: [{ data: { key: "LEGACY_PLURAL", title: "Legacy Plural Route Item" } }],
							existing: [],
							failed: [],
						},
						200,
					);
				}
			}
			if (mode === "legacy-add") {
				if (path === "/api/add/identifier" || path === "/api/add/identifiers") {
					return jsonResponse({ error: "not found" }, 404);
				}
				if (path === "/api/add") {
					return jsonResponse({ key: "LEGACY1", title: "Legacy Route Item" }, 200);
				}
			}
			if (mode === "existing" && path === "/api/add/identifier") {
				return jsonResponse(
					{
						added: [],
						existing: [{ key: "EX1", title: "Existing Paper" }],
						failed: [],
					},
					200,
				);
			}
			if (mode === "failed" && path === "/api/add/identifier") {
				return jsonResponse(
					{
						added: [],
						existing: [],
						failed: [{ error: "DOI not found" }, { error: "Crossref timeout" }],
					},
					200,
				);
			}
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;

		const transport = new ZincTransport({ fetch: mockFetch });
		const settings: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "desktop" };

		// Blank identifier rejected before hitting backend
		const blank = await transport.saveIdentifier(settings, "   ");
		expect(blank.ok).toBe(false);
		expect(hitPaths).toHaveLength(0);

		// Legacy fallback 1: /api/add/identifier (404) -> /api/add/identifiers (200)
		const viaIdentifiers = await transport.saveIdentifier(settings, "10.1000/legacy-plural");
		expect(viaIdentifiers).toEqual({
			ok: true,
			key: "LEGACY_PLURAL",
			title: "Legacy Plural Route Item",
			mode: "desktop",
		});
		expect(hitPaths).toContain("/api/add/identifier");
		expect(hitPaths).toContain("/api/add/identifiers");

		// Legacy fallback 2: /api/add/identifier (404) -> /api/add/identifiers (404) -> /api/add (200)
		mode = "legacy-add";
		const viaAdd = await transport.saveIdentifier(settings, "10.1000/legacy");
		expect(viaAdd).toEqual({
			ok: true,
			key: "LEGACY1",
			title: "Legacy Route Item",
			duplicate: undefined,
			mode: "desktop",
		});
		expect(hitPaths).toContain("/api/add");

		// Production /api/add/identifier (200) existing[] and failed[] payloads
		mode = "existing";
		const dup = await transport.saveIdentifier(settings, "10.1000/dup");
		expect(dup).toEqual({
			ok: true,
			key: "EX1",
			title: "Existing Paper",
			duplicate: true,
			mode: "desktop",
		});

		mode = "failed";
		const failed = await transport.saveIdentifier(settings, "10.1000/bad");
		expect(failed).toEqual({
			ok: false,
			error: "DOI not found; Crossref timeout",
			mode: "desktop",
		});
	});

	test("extractFallbackItemFromHtml parses Lancet citation_*, BBC JSON-LD, and Wikipedia HTML", () => {
		const lancet = extractFallbackItemFromHtml(
			{
				url: "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(26)00123-4/fulltext",
				title: "Global health - The Lancet",
				isPdf: false,
				html: `<html><head>
					<meta name="citation_title" content="Global health outcomes in 2026">
					<meta name="citation_author" content="Smith, Alice">
					<meta name="citation_journal_title" content="The Lancet">
					<meta name="citation_publication_date" content="2026/05/10">
					<meta name="citation_doi" content="10.1016/S0140-6736(26)00123-4">
					<meta name="citation_volume" content="407">
					<meta name="citation_firstpage" content="1200">
					<meta name="citation_lastpage" content="1212">
				</head></html>`,
			},
			["medicine"],
		);
		expect(lancet.itemType).toBe("journalArticle");
		expect(lancet.title).toBe("Global health outcomes in 2026");
		expect(lancet.publicationTitle).toBe("The Lancet");
		expect(lancet.DOI).toBe("10.1016/S0140-6736(26)00123-4");
		expect(lancet.pages).toBe("1200-1212");

		const bbc = extractFallbackItemFromHtml(
			{
				url: "https://www.bbc.co.uk/news/articles/c1234567890o",
				title: "Battery breakthrough - BBC News",
				isPdf: false,
				html: `<html><head><script type="application/ld+json">{
					"@type": "NewsArticle",
					"headline": "Breakthrough in battery storage",
					"author": [{"@type": "Person", "name": "Jane Reporter"}],
					"datePublished": "2026-11-15T09:30:00Z",
					"publisher": {"@type": "Organization", "name": "BBC News"}
				}</script></head></html>`,
			},
			[],
		);
		expect(bbc.itemType).toBe("newspaperArticle");
		expect(bbc.title).toBe("Breakthrough in battery storage");
		expect(bbc.publicationTitle).toBe("BBC News");

		const wiki = extractFallbackItemFromHtml(
			{
				url: "https://en.wikipedia.org/wiki/Mitochondrion",
				title: "Mitochondrion - Wikipedia",
				isPdf: false,
				html: `<html><head><meta property="og:title" content="Mitochondrion"></head></html>`,
			},
			[],
		);
		expect(wiki.itemType).toBe("encyclopediaArticle");
		expect(wiki.title).toBe("Mitochondrion");
		expect(wiki.encyclopediaTitle).toBe("Wikipedia");
	});

	test("Desktop HTTP falls back to /connector/saveItems with parsed HTML when older Desktop returns 403 forbidden origin on /api/add/url", async () => {
		let savedConnectorPayload: Record<string, unknown> | null = null;
		const hitPaths: string[] = [];

		const mockFetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = typeof input === "string" ? input : input.toString();
			const path = new URL(url).pathname;
			hitPaths.push(path);

			if (path === "/api/health") {
				return jsonResponse({ error: "not found" }, 404);
			}
			if (path === "/connector/ping") {
				return jsonResponse({ zinc: true, version: "0.4.11" }, 200);
			}
			if (path === "/api/add/url") {
				// Simulate older Zinc Desktop (<= 0.4.11) rejecting chrome-extension:// Origin.
				return jsonResponse({ error: "forbidden origin" }, 403);
			}
			if (path === "/connector/saveItems") {
				const parsed = JSON.parse(String(init?.body ?? "{}")) as {
					items?: Array<Record<string, unknown>>;
				};
				savedConnectorPayload = parsed.items?.[0] ?? null;
				return jsonResponse({ ok: true }, 201);
			}
			if (path === "/connector/sessionItems") {
				return jsonResponse({
					items: [
						{
							key: "DESKFB1",
							title: String(savedConnectorPayload?.title ?? ""),
							itemType: String(savedConnectorPayload?.itemType ?? "webpage"),
						},
					],
				});
			}
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;

		const transport = new ZincTransport({ fetch: mockFetch });
		const res = await transport.savePage(
			{ ...DEFAULT_SETTINGS, mode: "desktop" },
			{
				url: "https://www.bbc.co.uk/news/articles/c1234567890o",
				title: "Breakthrough in battery storage - BBC News",
				isPdf: false,
				html: `<!DOCTYPE html><html><head>
					<title>Breakthrough in battery storage - BBC News</title>
					<script type="application/ld+json">{
						"@type": "NewsArticle",
						"headline": "Breakthrough in battery storage",
						"publisher": {"@type": "Organization", "name": "BBC News"}
					}</script>
				</head><body></body></html>`,
			},
			{ tags: ["energy"] },
		);

		expect(res).toEqual({
			ok: true,
			key: "DESKFB1",
			title: "Breakthrough in battery storage",
			itemType: "newspaperArticle",
			mode: "desktop",
		});
		expect(hitPaths).toContain("/api/add/url");
		expect(hitPaths).toContain("/connector/saveItems");
		expect(savedConnectorPayload).toMatchObject({
			itemType: "newspaperArticle",
			title: "Breakthrough in battery storage",
			publicationTitle: "BBC News",
			tags: [{ tag: "energy" }],
		});
	});

	test("saveIdentifier falls back to Native Host in auto mode when Desktop HTTP returns 403 forbidden origin", async () => {
		const mockFetch = (async (input: string | URL | Request) => {
			const path = new URL(typeof input === "string" ? input : input.toString()).pathname;
			if (path === "/api/health") return jsonResponse({ ok: true, version: "0.4.11" });
			if (path === "/api/add/identifier") {
				return jsonResponse({ error: "forbidden origin" }, 403);
			}
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;

		const nativePort = new SimulatedHostPort("org.zinc.connector_host", "0.4.12", (req) => {
			if (req.method === "api" && req.path === "/api/add/identifier") {
				return {
					status: 201,
					body: {
						added: [{ data: { key: "NATDOI01", title: "Native DOI Paper", itemType: "journalArticle" } }],
						existing: [],
						failed: [],
					},
				};
			}
			return { status: 404, body: { error: "not found" } };
		});

		const transport = new ZincTransport({
			fetch: mockFetch,
			connectNative: () => nativePort,
		});
		const res = await transport.saveIdentifier(
			{ ...DEFAULT_SETTINGS, mode: "auto" },
			"10.1038/s41586-026-00001-x",
		);
		expect(res).toEqual({
			ok: true,
			key: "NATDOI01",
			title: "Native DOI Paper",
			itemType: "journalArticle",
			mode: "native",
		});
	});
});

describe("ZincTransport collection override and PDF attachment outcome", () => {
	type Recorded = { path: string; body: Record<string, unknown> };

	function desktopFetch(
		onAdd: (path: string, body: Record<string, unknown>) => Response,
		recorded: Recorded[] = [],
	): typeof fetch {
		return (async (input: string | URL | Request, init?: RequestInit) => {
			const path = new URL(typeof input === "string" ? input : input.toString()).pathname;
			if (path === "/api/health") return jsonResponse({ error: "not found" }, 404);
			if (path === "/connector/ping") return jsonResponse({ zinc: true, version: "0.9.0" }, 200);
			if (path.startsWith("/api/add/")) {
				const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
				recorded.push({ path, body });
				return onAdd(path, body);
			}
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;
	}

	const withDefault: ExtensionSettings = {
		...DEFAULT_SETTINGS,
		mode: "desktop",
		defaultCollectionKey: "C1",
	};
	const articlePage = {
		url: "https://journal.example/paper",
		title: "Paper",
		html: "<html></html>",
		isPdf: false,
		pdfUrl: "https://journal.example/files/paper.pdf",
	};
	const saved = (extra: Record<string, unknown> = {}) =>
		jsonResponse({ item: { data: { key: "ITEM1", title: "Paper" } }, ...extra }, 201);

	test("an explicit empty collectionKey saves to My Library instead of the default; omitted inherits it", async () => {
		const recorded: Recorded[] = [];
		const transport = new ZincTransport({
			fetch: desktopFetch((path) =>
				path === "/api/add/url"
					? saved()
					: jsonResponse({ added: [{ data: { key: "D1", title: "Id" } }], existing: [], failed: [] }),
				recorded),
		});

		await transport.savePage(withDefault, articlePage, { collectionKey: "" });
		await transport.saveIdentifier(withDefault, "10.1000/a1", { collectionKey: "" });
		expect(recorded.map((r) => r.body.collectionKey)).toEqual([undefined, undefined]);

		await transport.savePage(withDefault, articlePage, {});
		await transport.saveIdentifier(withDefault, "10.1000/a1");
		expect(recorded.slice(2).map((r) => r.body.collectionKey)).toEqual(["C1", "C1"]);

		await transport.savePage(withDefault, articlePage, { collectionKey: "C2" });
		expect(recorded.at(-1)?.body.collectionKey).toBe("C2");
	});

	test("asks Desktop to attach the advertised PDF and reports an attached PDF", async () => {
		const recorded: Recorded[] = [];
		const transport = new ZincTransport({
			fetch: desktopFetch(
				() => saved({ pdfAttached: true, pdfAttachmentKey: "ATT1" }),
				recorded,
			),
		});
		const res = await transport.savePage(withDefault, articlePage, { includePdf: true });
		expect(recorded[0]?.body).toMatchObject({
			pdfUrl: "https://journal.example/files/paper.pdf",
			attachPdf: true,
		});
		expect(res).toMatchObject({ ok: true, key: "ITEM1", pdfAttached: true });
		expect(res.ok && res.pdfError).toBeFalsy();
	});

	test("a direct PDF page attaches its own URL", async () => {
		const recorded: Recorded[] = [];
		const transport = new ZincTransport({
			fetch: desktopFetch(() => saved({ pdfAttached: true }), recorded),
		});
		await transport.savePage(
			withDefault,
			{ url: "https://journal.example/direct.pdf", title: "Direct", isPdf: true },
			{ includePdf: true },
		);
		expect(recorded[0]?.body).toMatchObject({
			pdfUrl: "https://journal.example/direct.pdf",
			attachPdf: true,
		});
	});

	test("includePdf with no known PDF URL still asks Desktop to attach (open-access fallback)", async () => {
		const recorded: Recorded[] = [];
		const transport = new ZincTransport({
			fetch: desktopFetch(() => saved({ pdfAttached: true, pdfAttachmentKey: "ATT9" }), recorded),
		});
		const res = await transport.savePage(
			withDefault,
			{ url: "https://journal.example/paper", title: "Paper", html: "<html></html>", isPdf: false },
			{ includePdf: true },
		);
		expect(recorded[0]?.body.attachPdf).toBe(true);
		expect(recorded[0]?.body).not.toHaveProperty("pdfUrl");
		expect(res).toMatchObject({ ok: true, pdfAttached: true, pdfAttachmentKey: "ATT9" });
	});

	test("preserves pdfAttachmentKey and the resolved pdfUrl reported by Desktop", async () => {
		const transport = new ZincTransport({
			fetch: desktopFetch(() =>
				saved({
					pdfAttached: true,
					pdfAttachmentKey: "ATT1",
					pdfUrl: "https://europepmc.org/articles/PMC1?pdf=render",
				}),
			),
		});
		const res = await transport.savePage(withDefault, articlePage, { includePdf: true });
		expect(res).toMatchObject({
			ok: true,
			pdfAttached: true,
			pdfAttachmentKey: "ATT1",
			pdfUrl: "https://europepmc.org/articles/PMC1?pdf=render",
		});
	});

	test("includePdf false never sends a PDF URL or attach flag", async () => {
		const recorded: Recorded[] = [];
		const transport = new ZincTransport({ fetch: desktopFetch(() => saved(), recorded) });
		const res = await transport.savePage(withDefault, articlePage, { includePdf: false });
		expect(recorded[0]?.body).not.toHaveProperty("pdfUrl");
		expect(recorded[0]?.body).not.toHaveProperty("attachPdf");
		expect(res).toMatchObject({ ok: true });
		expect(res.ok && res.pdfAttached).toBeUndefined();
	});

	test("a failed PDF download keeps the saved item and reports pdfAttached false with the error", async () => {
		const transport = new ZincTransport({
			fetch: desktopFetch(() =>
				saved({ pdfAttached: false, pdfError: "PDF download failed: not found (HTTP 404)" }),
			),
		});
		const res = await transport.savePage(withDefault, articlePage, { includePdf: true });
		expect(res).toMatchObject({
			ok: true,
			key: "ITEM1",
			pdfAttached: false,
			pdfError: "PDF download failed: not found (HTTP 404)",
		});
	});

	test("a backend that saved metadata only is not reported as having attached the PDF", async () => {
		const transport = new ZincTransport({ fetch: desktopFetch(() => saved()) });
		const res = await transport.savePage(withDefault, articlePage, { includePdf: true });
		expect(res).toMatchObject({ ok: true, key: "ITEM1", pdfAttached: false });
		expect(res.ok && res.pdfError).toContain("did not download the PDF");
	});

	test("a duplicate save never claims a PDF outcome", async () => {
		const transport = new ZincTransport({
			fetch: desktopFetch(() => jsonResponse({ existingKey: "OLD1", title: "Paper" }, 200)),
		});
		const res = await transport.savePage(withDefault, articlePage, { includePdf: true });
		expect(res).toMatchObject({ ok: true, key: "OLD1", duplicate: true });
		expect(res.ok && res.pdfAttached).toBeUndefined();
		expect(res.ok && res.pdfError).toBeUndefined();
	});

	test("the legacy saveItems fallback reports the PDF as not attached", async () => {
		const mockFetch = (async (input: string | URL | Request) => {
			const path = new URL(typeof input === "string" ? input : input.toString()).pathname;
			if (path === "/api/health") return jsonResponse({ error: "not found" }, 404);
			if (path === "/connector/ping") return jsonResponse({ zinc: true, version: "0.4.11" }, 200);
			if (path === "/api/add/url") return jsonResponse({ error: "forbidden origin" }, 403);
			if (path === "/connector/saveItems") return jsonResponse({ ok: true }, 201);
			return jsonResponse({ items: [{ key: "LEG1", title: "Paper" }] });
		}) as typeof fetch;
		const transport = new ZincTransport({ fetch: mockFetch });
		const res = await transport.savePage(withDefault, articlePage, { includePdf: true });
		expect(res).toMatchObject({ ok: true, pdfAttached: false });
		expect(res.ok && res.pdfError).toContain("Update Zinc Desktop");
	});
});

describe("ZincTransport existing-item lookup, PDF bytes, open and reveal", () => {
	interface Seen {
		method: string;
		path: string;
		search: string;
		body?: Record<string, unknown>;
	}

	function desktopRouter(
		routes: Record<string, (seen: Seen) => Response>,
		seen: Seen[] = [],
	): typeof fetch {
		return (async (input: string | URL | Request, init?: RequestInit) => {
			const url = new URL(typeof input === "string" ? input : input.toString());
			if (url.pathname === "/api/health") return jsonResponse({ ok: true, version: "1.0.0" });
			const entry: Seen = {
				method: init?.method ?? "GET",
				path: url.pathname,
				search: url.search,
				body: typeof init?.body === "string" ? JSON.parse(init.body) : undefined,
			};
			seen.push(entry);
			const route = routes[`${entry.method} ${url.pathname}`];
			return route ? route(entry) : jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;
	}

	const desktop: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "desktop", desktopPort: 23999 };
	const native: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "native" };
	const browser: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "browser" };
	const offlineFetch = (async () => {
		throw new TypeError("ECONNREFUSED");
	}) as unknown as typeof fetch;

	describe("lookupExistingItem", () => {
		test("queries /api/items/lookup with every given identifier and normalizes the match", async () => {
			const seen: Seen[] = [];
			const transport = new ZincTransport({
				fetch: desktopRouter(
					{
						"GET /api/items/lookup": () =>
							jsonResponse({
								key: "ITEM1",
								title: "Paper",
								itemType: "journalArticle",
								collections: ["COL1", 7, "COL2"],
								pdfAttachment: {
									key: "ATT1",
									title: "Full Text PDF",
									contentType: "application/pdf",
									hasFile: true,
								},
							}),
					},
					seen,
				),
			});
			const match = await transport.lookupExistingItem(desktop, {
				url: "https://j.example/a?x=1",
				canonicalUrl: "https://j.example/a",
				doi: "10.1000/a b",
				pmid: "123",
				arxiv: "2101.00001",
			});
			expect(match).toEqual({
				key: "ITEM1",
				title: "Paper",
				itemType: "journalArticle",
				collections: ["COL1", "COL2"],
				pdfAttachment: {
					key: "ATT1",
					title: "Full Text PDF",
					contentType: "application/pdf",
					hasFile: true,
				},
			});
			expect(Object.fromEntries(new URLSearchParams(seen[0]!.search))).toEqual({
				url: "https://j.example/a?x=1",
				canonicalUrl: "https://j.example/a",
				doi: "10.1000/a b",
				pmid: "123",
				arxiv: "2101.00001",
			});
		});

		test("unwraps { item } responses and omits an absent PDF attachment", async () => {
			const transport = new ZincTransport({
				fetch: desktopRouter({
					"GET /api/items/lookup": () =>
						jsonResponse({ item: { key: "ITEM2", title: "T", itemType: "webpage" } }),
				}),
			});
			expect(await transport.lookupExistingItem(desktop, { doi: "10.1/x" })).toEqual({
				key: "ITEM2",
				title: "T",
				itemType: "webpage",
				collections: [],
			});
		});

		test("returns null for no identifiers, 404, an empty body, errors, and offline", async () => {
			const seen: Seen[] = [];
			const none = new ZincTransport({ fetch: desktopRouter({}, seen) });
			expect(await none.lookupExistingItem(desktop, {})).toBeNull();
			expect(await none.lookupExistingItem(desktop, { url: "  ", doi: "" })).toBeNull();
			expect(seen).toHaveLength(0);

			expect(await none.lookupExistingItem(desktop, { url: "https://j.example/a" })).toBeNull();

			for (const route of [
				() => jsonResponse(null),
				() => jsonResponse({ found: false }),
				() => jsonResponse({ error: "x" }, 500),
			]) {
				const transport = new ZincTransport({
					fetch: desktopRouter({ "GET /api/items/lookup": route }),
				});
				expect(await transport.lookupExistingItem(desktop, { doi: "10.1/x" })).toBeNull();
			}

			const offline = new ZincTransport({ fetch: offlineFetch });
			expect(await offline.lookupExistingItem(desktop, { doi: "10.1/x" })).toBeNull();
		});

		test("auto mode falls back to native host when older Desktop returns 404 for lookup", async () => {
			const autoSettings: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "auto", desktopPort: 23999 };
			const port = new SimulatedHostPort("native", "host-1", (req) =>
				req.path?.startsWith("/api/items/lookup")
					? {
							status: 200,
							body: {
								found: true,
								item: { key: "NATITEM", title: "Native Match", itemType: "journalArticle", collections: [] },
							},
						}
					: { status: 404, body: {} },
			);
			const transport = new ZincTransport({
				fetch: desktopRouter({}),
				connectNative: () => port,
			});
			expect(await transport.lookupExistingItem(autoSettings, { doi: "10.1/x" })).toEqual({
				key: "NATITEM",
				title: "Native Match",
				itemType: "journalArticle",
				collections: [],
			});
			transport.dispose();
		});
	});

	describe("attachPdfBytes", () => {
		const pdf = { filename: "Smith 2020.pdf", dataBase64: "JVBERi0xLjQ=" };

		test("POSTs an imported_file attachment under the parent and returns its key", async () => {
			const seen: Seen[] = [];
			const transport = new ZincTransport({
				fetch: desktopRouter(
					{ "POST /api/add/file": () => jsonResponse({ attachment: { key: "ATT7" } }, 201) },
					seen,
				),
			});
			expect(await transport.attachPdfBytes(desktop, "PARENT1", pdf)).toEqual({
				ok: true,
				attachmentKey: "ATT7",
				mode: "desktop",
			});
			expect(seen[0]?.body).toEqual({
				mode: "imported_file",
				name: "Smith 2020.pdf",
				contentType: "application/pdf",
				dataBase64: "JVBERi0xLjQ=",
				parentKey: "PARENT1",
			});
		});

		test("accepts { key }, { item: { data: { key } } }, and { attachmentKey } responses", async () => {
			for (const reply of [{ key: "A1" }, { item: { data: { key: "A1" } } }, { attachmentKey: "A1" }]) {
				const transport = new ZincTransport({
					fetch: desktopRouter({ "POST /api/add/file": () => jsonResponse(reply, 201) }),
				});
				expect(await transport.attachPdfBytes(desktop, "P", pdf)).toMatchObject({
					ok: true,
					attachmentKey: "A1",
				});
			}
		});

		test("reports HTTP errors, a missing key, and offline", async () => {
			const failing = new ZincTransport({
				fetch: desktopRouter({
					"POST /api/add/file": () => jsonResponse({ error: "parent not found" }, 404),
				}),
			});
			expect(await failing.attachPdfBytes(desktop, "P", pdf)).toEqual({
				ok: false,
				mode: "desktop",
				error: "parent not found",
			});

			const keyless = new ZincTransport({
				fetch: desktopRouter({ "POST /api/add/file": () => jsonResponse({ ok: true }, 201) }),
			});
			expect((await keyless.attachPdfBytes(desktop, "P", pdf)).ok).toBe(false);

			const offline = new ZincTransport({ fetch: offlineFetch });
			expect(await offline.attachPdfBytes(desktop, "P", pdf)).toMatchObject({
				ok: false,
				mode: "offline",
			});
		});

		test("works through the native host", async () => {
			const port = new SimulatedHostPort("native", "host-1", (req) =>
				req.path === "/api/add/file"
					? { status: 201, body: { attachment: { key: "NATATT" } } }
					: { status: 404, body: {} },
			);
			const transport = new ZincTransport({ fetch: offlineFetch, connectNative: () => port });
			expect(await transport.attachPdfBytes(native, "P", pdf)).toEqual({
				ok: true,
				attachmentKey: "NATATT",
				mode: "native",
			});
			expect(port.calls.find((c) => c.path === "/api/add/file")?.body).toMatchObject({
				parentKey: "P",
				dataBase64: pdf.dataBase64,
			});
			transport.dispose();
		});
	});

	describe("openAttachment", () => {
		test("Desktop GUI opens the attachment inside the app", async () => {
			const seen: Seen[] = [];
			const transport = new ZincTransport({
				fetch: desktopRouter(
					{
						"GET /api/internal/role": () => jsonResponse({ role: "gui" }),
						"POST /api/ui/reveal": () => jsonResponse({ ok: true }),
					},
					seen,
				),
			});
			expect(await transport.openAttachment(desktop, "ITEM1", "ATT1")).toEqual({
				ok: true,
				openedInApp: true,
			});
			expect(seen.find((s) => s.path === "/api/ui/reveal")?.body).toEqual({
				key: "ITEM1",
				open: true,
				openAttachment: "ATT1",
			});
		});

		test("a --serve daemon in auto mode falls back to native host to reveal or read the PDF", async () => {
			const autoSettings: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "auto", desktopPort: 23999 };
			const port = new SimulatedHostPort("native", "host-1", (req) => {
				if (req.method === "revealInApp") return { status: 404, body: { error: "unknown method" } };
				if (req.path === "/api/attachments/ATT1/file") {
					return { status: 200, body: { pdf: true } };
				}
				return { status: 404, body: {} };
			});
			const transport = new ZincTransport({
				fetch: desktopRouter({ "GET /api/internal/role": () => jsonResponse({ role: "serve" }) }),
				connectNative: () => port,
			});
			const res = await transport.openAttachment(autoSettings, "ITEM1", "ATT1");
			expect(res.ok && res.pdfBase64 && decodeUtf8(decodeBase64(res.pdfBase64))).toBe('{"pdf":true}');
			transport.dispose();
		});

		test("a --serve daemon returns a loopback file URL instead of revealing", async () => {
			const seen: Seen[] = [];
			const transport = new ZincTransport({
				fetch: desktopRouter({ "GET /api/internal/role": () => jsonResponse({ role: "serve" }) }, seen),
			});
			expect(await transport.openAttachment(desktop, "ITEM1", "AT/T 1")).toEqual({
				ok: true,
				openUrl: "http://127.0.0.1:23999/api/attachments/AT%2FT%201/file",
			});
			expect(seen.some((s) => s.path === "/api/ui/reveal")).toBe(false);
		});

		test("an older Desktop without the role endpoint is treated as a daemon", async () => {
			const transport = new ZincTransport({ fetch: desktopRouter({}) });
			expect(await transport.openAttachment(desktop, "ITEM1", "ATT1")).toEqual({
				ok: true,
				openUrl: "http://127.0.0.1:23999/api/attachments/ATT1/file",
			});
		});

		test("a GUI whose reveal call fails falls back to the loopback file URL", async () => {
			const transport = new ZincTransport({
				fetch: desktopRouter({
					"GET /api/internal/role": () => jsonResponse({ role: "gui" }),
					"POST /api/ui/reveal": () => jsonResponse({ error: "no window" }, 500),
				}),
			});
			expect(await transport.openAttachment(desktop, "ITEM1", "ATT1")).toMatchObject({
				ok: true,
				openUrl: "http://127.0.0.1:23999/api/attachments/ATT1/file",
			});
		});

		test("native host reveals in the app when revealInApp succeeds", async () => {
			const port = new SimulatedHostPort("native", "host-1", (req) =>
				req.method === "revealInApp" ? { status: 200, body: { ok: true } } : { status: 404, body: {} },
			);
			const transport = new ZincTransport({ fetch: offlineFetch, connectNative: () => port });
			expect(await transport.openAttachment(native, "ITEM1", "ATT1")).toEqual({
				ok: true,
				openedInApp: true,
			});
			expect(port.calls.find((c) => c.method === "revealInApp")?.body).toEqual({
				key: "ITEM1",
				open: true,
			});
			expect(port.calls.some((c) => c.path?.includes("/file"))).toBe(false);
			transport.dispose();
		});

		test("native host without revealInApp returns the PDF bytes as base64", async () => {
			const port = new SimulatedHostPort("native", "host-1", (req) =>
				req.path === "/api/attachments/ATT1/file"
					? { status: 200, body: { pdf: true } }
					: { status: 404, body: { error: "unknown method" } },
			);
			const transport = new ZincTransport({ fetch: offlineFetch, connectNative: () => port });
			const res = await transport.openAttachment(native, "ITEM1", "ATT1");
			expect(res.ok && res.pdfBase64 && decodeUtf8(decodeBase64(res.pdfBase64))).toBe('{"pdf":true}');
			transport.dispose();
		});

		test("browser library returns the stored file bytes, and reports a missing file", async () => {
			const makeTransport = (status: number) => {
				const port = new SimulatedHostPort("zinc-db", "browser-1", (req) =>
					req.path === "/api/attachments/ATT1/file"
						? { status, body: status === 200 ? { pdf: true } : { error: "missing" } }
						: { status: 404, body: {} },
				);
				return new ZincTransport({
					fetch: offlineFetch,
					ensureBrowserDb: async () => { },
					connectBrowserDb: () => port,
				});
			};

			const ok = await makeTransport(200).openAttachment(browser, "ITEM1", "ATT1");
			expect(ok.ok && ok.pdfBase64 && decodeUtf8(decodeBase64(ok.pdfBase64))).toBe('{"pdf":true}');

			expect(await makeTransport(404).openAttachment(browser, "ITEM1", "ATT1")).toEqual({
				ok: false,
				error: "Could not read the PDF (HTTP 404)",
			});
		});

		test("reports an error when no backend is reachable", async () => {
			const transport = new ZincTransport({ fetch: offlineFetch });
			expect((await transport.openAttachment(desktop, "ITEM1", "ATT1")).ok).toBe(false);
		});
	});

	describe("revealItem", () => {
		test("Desktop GUI shows the item without opening a tab", async () => {
			const seen: Seen[] = [];
			const transport = new ZincTransport({
				fetch: desktopRouter(
					{
						"GET /api/internal/role": () => jsonResponse({ role: "gui" }),
						"POST /api/ui/reveal": () => jsonResponse({ ok: true }),
					},
					seen,
				),
			});
			expect(await transport.revealItem(desktop, "ITEM1")).toEqual({ ok: true, openedInApp: true });
			expect(seen.find((s) => s.path === "/api/ui/reveal")?.body).toEqual({
				key: "ITEM1",
				open: false,
			});
		});

		test("a --serve daemon, a failed reveal, and no backend all ask the caller to open the library", async () => {
			const daemon = new ZincTransport({
				fetch: desktopRouter({ "GET /api/internal/role": () => jsonResponse({ role: "serve" }) }),
			});
			expect(await daemon.revealItem(desktop, "ITEM1")).toEqual({ ok: true, openLibrary: true });

			const broken = new ZincTransport({
				fetch: desktopRouter({
					"GET /api/internal/role": () => jsonResponse({ role: "gui" }),
					"POST /api/ui/reveal": () => jsonResponse({ error: "x" }, 500),
				}),
			});
			expect(await broken.revealItem(desktop, "ITEM1")).toEqual({ ok: true, openLibrary: true });

			const offline = new ZincTransport({ fetch: offlineFetch });
			expect(await offline.revealItem(desktop, "ITEM1")).toEqual({ ok: true, openLibrary: true });
		});

		test("native host reveals via revealInApp and falls back to openLibrary when unsupported", async () => {
			const supported = new SimulatedHostPort("native", "host-1", (req) =>
				req.method === "revealInApp" ? { status: 200, body: {} } : { status: 404, body: {} },
			);
			const withSupport = new ZincTransport({ fetch: offlineFetch, connectNative: () => supported });
			expect(await withSupport.revealItem(native, "ITEM1")).toEqual({ ok: true, openedInApp: true });
			expect(supported.calls.find((c) => c.method === "revealInApp")?.body).toEqual({
				key: "ITEM1",
				open: false,
			});
			withSupport.dispose();

			const legacy = new SimulatedHostPort("native", "host-0", () => ({ status: 404, body: {} }));
			const without = new ZincTransport({ fetch: offlineFetch, connectNative: () => legacy });
			expect(await without.revealItem(native, "ITEM1")).toEqual({ ok: true, openLibrary: true });
			without.dispose();
		});

		test("opens the PDF in Desktop GUI when attachmentKey is passed, and launches Desktop via native host when --serve is running", async () => {
			const seen: Seen[] = [];
			const guiTransport = new ZincTransport({
				fetch: desktopRouter(
					{
						"GET /api/internal/role": () => jsonResponse({ role: "gui" }),
						"POST /api/ui/reveal": () => jsonResponse({ ok: true }),
					},
					seen,
				),
			});
			expect(await guiTransport.revealItem(desktop, "ITEM1", "ATT1")).toEqual({
				ok: true,
				openedInApp: true,
			});
			expect(seen.find((s) => s.path === "/api/ui/reveal")?.body).toEqual({
				key: "ITEM1",
				open: true,
				openAttachment: "ATT1",
			});

			const autoSettings: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "auto", desktopPort: 23999 };
			const port = new SimulatedHostPort("native", "host-1", (req) =>
				req.method === "revealInApp" ? { status: 200, body: { ok: true } } : { status: 404, body: {} },
			);
			const serveTransport = new ZincTransport({
				fetch: desktopRouter({ "GET /api/internal/role": () => jsonResponse({ role: "serve" }) }),
				connectNative: () => port,
			});
			expect(await serveTransport.revealItem(autoSettings, "ITEM1", "ATT1")).toEqual({
				ok: true,
				openedInApp: true,
			});
			expect(port.calls.find((c) => c.method === "revealInApp")?.body).toEqual({
				key: "ITEM1",
				open: true,
				openAttachment: "ATT1",
			});
			serveTransport.dispose();
		});
	});
});

describe("ZincTransport favIconUrl forwarding", () => {
	const desktop: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "desktop", desktopPort: 23120 };

	test("savePage includes favIconUrl in POST /api/add/url body when present and omits it when absent", async () => {
		const recorded: Array<Record<string, unknown>> = [];
		const mockFetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const path = new URL(typeof input === "string" ? input : input.toString()).pathname;
			if (path === "/api/health") return jsonResponse({ ok: true, version: "1.0.0" });
			if (path === "/api/add/url") {
				recorded.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
				return jsonResponse({ item: { data: { key: "K1", title: "Article" } } }, 201);
			}
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;

		const transport = new ZincTransport({ fetch: mockFetch });

		await transport.savePage(
			desktop,
			{
				url: "https://onlinelibrary.wiley.com/doi/10.1000/abc",
				title: "Wiley Article",
				isPdf: false,
				favIconUrl: "https://onlinelibrary.wiley.com/favicon.ico",
			},
			{ includePdf: false },
		);
		expect(recorded[0]).toHaveProperty("favIconUrl", "https://onlinelibrary.wiley.com/favicon.ico");

		await transport.savePage(
			desktop,
			{
				url: "https://onlinelibrary.wiley.com/doi/10.1000/def",
				title: "No Icon Article",
				isPdf: false,
			},
			{ includePdf: false },
		);
		expect(recorded[1]).not.toHaveProperty("favIconUrl");

		await transport.savePage(
			desktop,
			{
				url: "https://onlinelibrary.wiley.com/doi/10.1000/ghi",
				title: "Blank Icon Article",
				isPdf: false,
				favIconUrl: "   ",
			},
			{ includePdf: false },
		);
		expect(recorded[2]).not.toHaveProperty("favIconUrl");
	});

	test("savePageViaConnectorSaveItems includes favIconUrl in POST /connector/saveItems body when present and omits it when absent", async () => {
		const saveItemsBodies: Array<Record<string, unknown>> = [];
		const mockFetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const path = new URL(typeof input === "string" ? input : input.toString()).pathname;
			if (path === "/api/health") return jsonResponse({ error: "not found" }, 404);
			if (path === "/connector/ping") return jsonResponse({ zinc: true, version: "0.4.11" }, 200);
			if (path === "/api/add/url") return jsonResponse({ error: "forbidden origin" }, 403);
			if (path === "/connector/saveItems") {
				saveItemsBodies.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
				return jsonResponse({ ok: true }, 201);
			}
			if (path === "/connector/sessionItems") {
				return jsonResponse({ items: [{ key: "LEG1", title: "Article", itemType: "webpage" }] });
			}
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;

		const transport = new ZincTransport({ fetch: mockFetch });

		await transport.savePage(
			desktop,
			{
				url: "https://onlinelibrary.wiley.com/doi/10.1000/abc",
				title: "Wiley Article",
				isPdf: false,
				favIconUrl: "https://onlinelibrary.wiley.com/favicon.ico",
			},
			{ includePdf: false },
		);
		expect(saveItemsBodies[0]).toMatchObject({
			uri: "https://onlinelibrary.wiley.com/doi/10.1000/abc",
			favIconUrl: "https://onlinelibrary.wiley.com/favicon.ico",
		});

		await transport.savePage(
			desktop,
			{
				url: "https://onlinelibrary.wiley.com/doi/10.1000/def",
				title: "No Icon Article",
				isPdf: false,
			},
			{ includePdf: false },
		);
		expect(saveItemsBodies[1]).toMatchObject({
			uri: "https://onlinelibrary.wiley.com/doi/10.1000/def",
		});
		expect(saveItemsBodies[1]).not.toHaveProperty("favIconUrl");
	});
});

describe("desktop access token and pairing", () => {
	const TOKEN = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

	test("sends Authorization: Bearer <token> on Desktop /api writes when apiToken is configured", async () => {
		const seenAuth: Array<string | null> = [];
		const mockFetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = new URL(typeof input === "string" ? input : input.toString());
			if (url.pathname === "/api/health") return jsonResponse({ ok: true, version: "0.8.0" });
			if (url.pathname === "/api/add/url") {
				const h = new Headers(init?.headers);
				seenAuth.push(h.get("Authorization"));
				return jsonResponse({ item: { data: { key: "AUTH0001", title: "Secured Paper" } } }, 201);
			}
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;

		const transport = new ZincTransport({ fetch: mockFetch });
		const res = await transport.savePage(
			{ ...DEFAULT_SETTINGS, mode: "desktop", desktopPort: 23999, apiToken: TOKEN },
			{ url: "https://example.org/paper", title: "Secured Paper", isPdf: false },
			{ includePdf: false },
		);
		expect(res.ok).toBe(true);
		expect(seenAuth).toEqual([`Bearer ${TOKEN}`]);
	});

	test("auto-acquires token from native host on 401, persists it via onApiToken, and retries", async () => {
		const persisted: string[] = [];
		let addCalls = 0;
		const mockFetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = new URL(typeof input === "string" ? input : input.toString());
			if (url.pathname === "/api/health") return jsonResponse({ ok: true, version: "0.8.0" });
			if (url.pathname === "/api/add/url") {
				addCalls++;
				const auth = new Headers(init?.headers).get("Authorization");
				if (auth !== `Bearer ${TOKEN}`) {
					return jsonResponse({ error: "access token required", code: "AUTH_REQUIRED" }, 401);
				}
				return jsonResponse({ item: { data: { key: "PAIR0001", title: "Retried Paper" } } }, 201);
			}
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;

		const nativePort = new SimulatedHostPort("native", "host-1", (req) => {
			if (req.method === "apiToken") return { status: 200, body: { token: TOKEN } };
			return { status: 404, body: { error: "not found" } };
		});

		const transport = new ZincTransport({
			fetch: mockFetch,
			connectNative: () => nativePort,
			onApiToken: (tok) => {
				persisted.push(tok);
			},
		});
		const res = await transport.savePage(
			{ ...DEFAULT_SETTINGS, mode: "desktop", desktopPort: 23999 },
			{ url: "https://example.org/retry", title: "Retried Paper", isPdf: false },
			{ includePdf: false },
		);
		expect(res.ok).toBe(true);
		expect(addCalls).toBe(2);
		expect(persisted).toEqual([TOKEN]);
		transport.dispose();
	});

	test("pairWithDesktop falls back to POST /api/auth/pair when native host is unavailable", async () => {
		const persisted: string[] = [];
		const mockFetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = new URL(typeof input === "string" ? input : input.toString());
			if (url.pathname === "/api/auth/pair" && init?.method === "POST") {
				return jsonResponse({ ok: true, token: TOKEN }, 200);
			}
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;

		const transport = new ZincTransport({
			fetch: mockFetch,
			connectNative: () => {
				throw new Error("no native host");
			},
			onApiToken: (tok) => {
				persisted.push(tok);
			},
		});
		const paired = await transport.pairWithDesktop({
			...DEFAULT_SETTINGS,
			mode: "desktop",
			desktopPort: 23999,
		});
		expect(paired).toEqual({ ok: true, token: TOKEN, source: "desktop" });
		expect(persisted).toEqual([TOKEN]);
	});
});
