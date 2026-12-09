// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, test } from "bun:test";
import { decodeBase64, decodeUtf8, encodeBase64, encodeUtf8 } from "../src/protocol.ts";
import { ZincTransport } from "../src/transport.ts";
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
	test("Tier 1 (Desktop HTTP): probes /api/health, lists collections, saves URL & identifier", async () => {
		const requests: Array<{ url: string; method: string; body?: unknown }> = [];

		const mockFetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = typeof input === "string" ? input : input.toString();
			const method = init?.method ?? "GET";
			const body = typeof init?.body === "string" ? JSON.parse(init.body) : undefined;
			requests.push({ url, method, body });

			if (url.endsWith("/api/health")) {
				return jsonResponse({ ok: true, version: "0.4.2" });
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
				return jsonResponse({ error: "not found" }, 404);
			}
			if (url.endsWith("/api/add/identifiers")) {
				return jsonResponse({
					added: [{ data: { key: "DOI12345", title: "Attention Is All You Need" } }],
					existing: [],
					failed: [],
				});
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
			html: "<html><head><title>Paper</title></head></html>",
			collectionKey: "COL1",
			tags: ["surgery", "review"],
			enrich: true,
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
	});

	test("Tier 1 fallback: accepts /connector/ping when /api/health returns 404", async () => {
		const mockFetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url.endsWith("/api/health")) return jsonResponse({ error: "not found" }, 404);
			if (url.endsWith("/connector/ping")) {
				return jsonResponse({ zinc: true, version: "0.5.0", gpui: true });
			}
			return jsonResponse({ error: "not found" }, 404);
		}) as typeof fetch;

		const transport = new ZincTransport({ fetch: mockFetch });
		const probe = await transport.probe(DEFAULT_SETTINGS);
		expect(probe).toEqual({ mode: "desktop", desktopVersion: "0.5.0" });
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
		expect(connectedHost).toBe("com.zotero_next.connector_host");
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
						body: { item: { data: { key: "WASM42", title: "Saved In Browser" } } },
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
			html: "<html><head></head></html>",
			isPdf: false,
		});
		expect(saved).toEqual({
			ok: true,
			key: "WASM42",
			title: "Saved In Browser",
			duplicate: undefined,
			mode: "browser",
		});

		// Simulate offscreen eviction on the SAME transport -> next call must re-ensure offscreen & reconnect
		activePort.simulateCrash();
		const colsAfter = await transport.listCollections(DEFAULT_SETTINGS);
		expect(colsAfter.mode).toBe("browser");
		expect(ensuredCount).toBe(2);

		transport.dispose();
	});

	test("Browser WASM Library falls back to saveItems when /api/add/url returns 404", async () => {
		const browserPort = new SimulatedHostPort("zinc-db", "browser-0.2", (req) => {
			if (req.method === "api" && req.path === "/api/add/url") {
				return { status: 404, body: { error: "not found" } };
			}
			if (req.method === "saveItems") {
				return { status: 201, body: {} };
			}
			if (req.method === "sessionItems") {
				return {
					status: 200,
					body: { items: [{ data: { key: "FALLBACK1", title: "Saved via saveItems" } }] },
				};
			}
			return { status: 200, body: {} };
		});

		const transport = new ZincTransport({
			ensureBrowserDb: async () => {},
			connectBrowserDb: () => browserPort,
		});

		const settings: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "browser" };
		const saved = await transport.savePage(settings, {
			url: "https://example.org/article",
			title: "Article",
			isPdf: false,
		});
		expect(saved).toEqual({
			ok: true,
			key: "FALLBACK1",
			title: "Saved via saveItems",
			mode: "browser",
		});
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
});
