// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import {
	canUseDirectBrowserDb,
	connectBrowserDbPort,
	directBrowserDbHost,
	ensureOffscreenDocument,
	hasOffscreenApi,
	installBackgroundListeners,
	saveSettings,
	transport,
} from "../src/background.ts";
import {
	BROWSER_DB_PORT_NAME,
	DirectBrowserDbHost,
	canHostDirectWorker,
	type WorkerErrorEventLike,
	type WorkerLike,
	type WorkerMessageEventLike,
} from "../src/browser_db_host.ts";
import { FramedPortClient, encodeBase64, encodeUtf8 } from "../src/protocol.ts";
import {
	type ChromeApi,
	type ChromeMessageSender,
	type ChromeTab,
	type PortLike,
} from "../src/types.ts";

const FIREFOX_EXT_ID = "zinc@borakati.dev";
const FIREFOX_UUID = "11111111-2222-3333-4444-555555555555";

class FakeDbWorker implements WorkerLike {
	readonly url: string;
	readonly options?: { type?: "module" | "classic" };
	readonly received: unknown[] = [];
	terminated = false;
	onmessage: ((event: WorkerMessageEventLike) => void) | null = null;
	onerror: ((event: WorkerErrorEventLike) => void) | null = null;
	onPost?: (msg: unknown, worker: FakeDbWorker) => void;

	constructor(url: string, options?: { type?: "module" | "classic" }) {
		this.url = url;
		this.options = options;
	}

	postMessage(message: unknown): void {
		this.received.push(message);
		this.onPost?.(message, this);
	}

	terminate(): void {
		this.terminated = true;
	}

	emitMessage(data: unknown): void {
		this.onmessage?.({ data });
	}

	emitError(event: WorkerErrorEventLike): void {
		this.onerror?.(event);
	}
}

interface MockExternalPort {
	hostPort: PortLike;
	receivedFromHost: unknown[];
	disconnectedByHost: boolean;
	sendFromPage(message: unknown): void;
	disconnectFromPage(): void;
}

function createMockExternalPort(
	name: string,
	sender?: ChromeMessageSender,
): MockExternalPort {
	const msgListeners = new Set<(message: unknown, port: PortLike) => void>();
	const discListeners = new Set<(port: PortLike) => void>();
	const receivedFromHost: unknown[] = [];
	let disconnectedByHost = false;

	const hostPort: PortLike = {
		name,
		sender,
		postMessage(message: unknown) {
			if (disconnectedByHost) {
				throw new Error("Attempting to use a disconnected port object");
			}
			receivedFromHost.push(message);
		},
		disconnect() {
			disconnectedByHost = true;
		},
		onMessage: {
			addListener: (cb) => msgListeners.add(cb),
			removeListener: (cb) => msgListeners.delete(cb),
		},
		onDisconnect: {
			addListener: (cb) => discListeners.add(cb),
			removeListener: (cb) => discListeners.delete(cb),
		},
	};

	return {
		hostPort,
		receivedFromHost,
		get disconnectedByHost() {
			return disconnectedByHost;
		},
		sendFromPage(message: unknown) {
			for (const cb of [...msgListeners]) cb(message, hostPort);
		},
		disconnectFromPage() {
			for (const cb of [...discListeners]) cb(hostPort);
		},
	};
}

function attachStandardDbProtocol(
	worker: FakeDbWorker,
	opts: {
		collections?: Array<{ key: string; name: string; parentKey: null }>;
		savedItem?: { key: string; title: string; itemType?: string };
		autoReply?: boolean;
		dataVersion?: number;
	} = {},
): void {
	const collections = opts.collections ?? [{ key: "FX1", name: "Firefox Reads", parentKey: null }];
	const savedItem = opts.savedItem ?? {
		key: "FXITEM1",
		title: "Firefox Saved Paper",
		itemType: "journalArticle",
	};
	let dataVersion = opts.dataVersion ?? 1;

	worker.onPost = (raw) => {
		if (opts.autoReply === false) return;
		const env = raw as { p?: number; m?: Record<string, unknown>; gone?: boolean };
		if (env.gone || env.p === undefined || !env.m) return;
		const p = env.p;
		const m = env.m;

		if (m.t === "hello") {
			worker.emitMessage({
				p,
				m: {
					t: "hello",
					id: m.id,
					version: "browser-0.2",
					db: "/opfs/zinc/library.sqlite",
					pid: 0,
					proto: 2,
				},
			});
			return;
		}

		if (m.t === "req") {
			const id = m.id;
			const path = String(m.path ?? "");
			const http = String(m.http ?? "GET");

			const sendJson = (status: number, bodyObj: unknown) => {
				const bytes = encodeUtf8(JSON.stringify(bodyObj));
				worker.emitMessage({
					p,
					m: {
						t: "res",
						id,
						status,
						headers: { "Content-Type": "application/json" },
						n: 1,
					},
				});
				worker.emitMessage({
					p,
					m: {
						t: "rc",
						id,
						seq: 0,
						data: encodeBase64(bytes),
					},
				});
			};

			if (http === "GET" && path === "/api/collections") {
				sendJson(200, collections);
				return;
			}
			if (http === "POST" && path === "/api/add/url") {
				sendJson(201, { item: { data: savedItem } });
				worker.emitMessage({ t: "changed", dataVersion: ++dataVersion });
				return;
			}
			sendJson(404, { error: "not found", path });
		}
	};
}

type OnMessageListener = (
	message: unknown,
	sender: ChromeMessageSender,
	sendResponse: (response?: unknown) => void,
) => boolean | void;

interface FirefoxMockHarness {
	chrome: ChromeApi;
	storageData: Record<string, unknown>;
	messageListeners: OnMessageListener[];
	connectListeners: Array<(port: PortLike) => void>;
	runtimeConnectCalls: number;
	tabsById: Map<number, ChromeTab>;
	dispatchMessage(
		msg: unknown,
		sender?: ChromeMessageSender,
	): Promise<{ handled: boolean; response: unknown }>;
	emitIncomingConnect(port: PortLike): void;
}

function createFirefoxMockChrome(): FirefoxMockHarness {
	const storageData: Record<string, unknown> = {};
	const messageListeners: OnMessageListener[] = [];
	const connectListeners: Array<(port: PortLike) => void> = [];
	const tabsById = new Map<number, ChromeTab>();

	const harness: FirefoxMockHarness = {
		chrome: undefined as unknown as ChromeApi,
		storageData,
		messageListeners,
		connectListeners,
		runtimeConnectCalls: 0,
		tabsById,
		dispatchMessage(
			msg: unknown,
			sender: ChromeMessageSender = {
				id: FIREFOX_EXT_ID,
				url: `moz-extension://${FIREFOX_UUID}/library/library.html?mode=browser`,
			},
		) {
			return new Promise((resolve) => {
				const listener = messageListeners[messageListeners.length - 1]!;
				let responded = false;
				const ret = listener(msg, sender, (response) => {
					responded = true;
					resolve({ handled: true, response });
				});
				if (!ret && !responded) {
					resolve({ handled: false, response: undefined });
				}
			});
		},
		emitIncomingConnect(port: PortLike) {
			for (const cb of [...connectListeners]) cb(port);
		},
	};

	const api: ChromeApi = {
		runtime: {
			id: FIREFOX_EXT_ID,
			getURL: (path: string) => `moz-extension://${FIREFOX_UUID}/${path.replace(/^\/+/, "")}`,
			connect: () => {
				// Simulate the Firefox background-page gotcha: self-connect must never be used.
				harness.runtimeConnectCalls++;
				throw new Error("Firefox background page cannot runtime.connect() to itself");
			},
			connectNative: () => {
				throw new Error("Native messaging host not found");
			},
			onConnect: {
				addListener: (cb) => {
					connectListeners.push(cb);
				},
				removeListener: (cb) => {
					const idx = connectListeners.indexOf(cb);
					if (idx >= 0) connectListeners.splice(idx, 1);
				},
			},
			sendMessage: async () => ({ ok: true }),
			onMessage: {
				addListener: (cb) => {
					messageListeners.push(cb);
				},
				removeListener: (cb) => {
					const idx = messageListeners.indexOf(cb);
					if (idx >= 0) messageListeners.splice(idx, 1);
				},
			},
			onInstalled: {
				addListener: () => {},
				removeListener: () => {},
			},
		},
		storage: {
			local: {
				async get(keys) {
					if (typeof keys === "string") return { [keys]: storageData[keys] };
					if (Array.isArray(keys)) {
						const out: Record<string, unknown> = {};
						for (const k of keys) out[k] = storageData[k];
						return out;
					}
					return { ...storageData };
				},
				async set(items) {
					Object.assign(storageData, items);
				},
				async remove(keys) {
					const list = Array.isArray(keys) ? keys : [keys];
					for (const k of list) delete storageData[k];
				},
			},
		},
		// Firefox MV3 does NOT provide chrome.offscreen
		offscreen: undefined,
		tabs: {
			async query() {
				return [];
			},
			async get(tabId) {
				const tab = tabsById.get(tabId);
				if (!tab) throw new Error(`No tab ${tabId}`);
				return tab;
			},
			async create(props) {
				return { id: 901, url: props.url, active: props.active };
			},
			async update(tabId, props) {
				return { id: tabId, active: props.active };
			},
			async sendMessage() {
				return { ok: true } as never;
			},
		},
		action: {
			setIcon() {},
			setTitle() {},
			setBadgeText() {},
			setBadgeBackgroundColor() {},
			setBadgeTextColor() {},
		},
	};

	harness.chrome = api;
	return harness;
}

const originalChrome = globalThis.chrome;
const originalFetch = globalThis.fetch;
const originalWorker = globalThis.Worker;

let firefox: FirefoxMockHarness;

beforeEach(() => {
	directBrowserDbHost.reset();
	directBrowserDbHost.setWorkerFactory(undefined);
	transport.dispose();
	firefox = createFirefoxMockChrome();
	globalThis.chrome = firefox.chrome;
	installBackgroundListeners();
});

afterEach(() => {
	directBrowserDbHost.reset();
	directBrowserDbHost.setWorkerFactory(undefined);
	transport.dispose();
	globalThis.chrome = originalChrome;
	globalThis.fetch = originalFetch;
	globalThis.Worker = originalWorker;
});

describe("DirectBrowserDbHost — standalone unit behavior", () => {
	test("starts lazily, is idempotent across concurrent calls, and routes external & local ports identically to offscreen.js", async () => {
		const created: FakeDbWorker[] = [];
		const connectListeners: Array<(port: PortLike) => void> = [];
		const host = new DirectBrowserDbHost({
			createWorker: (url, options) => {
				const w = new FakeDbWorker(url, options);
				attachStandardDbProtocol(w);
				created.push(w);
				return w;
			},
		});

		const runtime = {
			id: FIREFOX_EXT_ID,
			onConnect: {
				addListener: (cb: (port: PortLike) => void) => connectListeners.push(cb),
				removeListener: (cb: (port: PortLike) => void) => {
					const idx = connectListeners.indexOf(cb);
					if (idx >= 0) connectListeners.splice(idx, 1);
				},
			},
		};

		expect(host.isActive()).toBe(false);
		expect(host.getState()).toEqual({ t: "idle" });

		const workerUrl = `moz-extension://${FIREFOX_UUID}/library/db-worker.js`;
		await Promise.all([
			host.ensureStarted(workerUrl, runtime),
			host.ensureStarted(workerUrl, runtime),
			host.ensureStarted(workerUrl, runtime),
		]);

		expect(created).toHaveLength(1);
		expect(created[0]!.url).toBe(workerUrl);
		expect(created[0]!.options).toEqual({ type: "module" });
		expect(connectListeners).toHaveLength(1);
		expect(host.isActive()).toBe(true);
		expect(host.getState()).toEqual({ t: "starting" });

		// Worker lifecycle ready notice
		created[0]!.emitMessage({ t: "ready" });
		expect(host.getState()).toEqual({ t: "ready" });

		// Ignore unrelated port names and reject foreign extension ports
		const unrelated = createMockExternalPort("some-other-port");
		connectListeners[0]!(unrelated.hostPort);
		expect(host.getPortCount()).toBe(0);
		expect(unrelated.disconnectedByHost).toBe(false);

		const foreign = createMockExternalPort(BROWSER_DB_PORT_NAME, { id: "evil@extension" });
		connectListeners[0]!(foreign.hostPort);
		expect(host.getPortCount()).toBe(0);
		expect(foreign.disconnectedByHost).toBe(true);

		// External moz-extension://library/library.html port gets port id 1
		const libraryTab = createMockExternalPort(BROWSER_DB_PORT_NAME, {
			id: FIREFOX_EXT_ID,
			url: `moz-extension://${FIREFOX_UUID}/library/library.html?mode=browser`,
		});
		connectListeners[0]!(libraryTab.hostPort);
		expect(host.getPortCount()).toBe(1);

		libraryTab.sendFromPage({ t: "hello", id: "tab-h1" });
		expect(created[0]!.received[0]).toEqual({ p: 1, m: { t: "hello", id: "tab-h1" } });
		expect(libraryTab.receivedFromHost[0]).toEqual({
			t: "hello",
			id: "tab-h1",
			version: "browser-0.2",
			db: "/opfs/zinc/library.sqlite",
			pid: 0,
			proto: 2,
		});

		// Local loopback port gets sequential port id 2 and speaks full FramedPortClient RPC
		const localPort = host.connectLocalPort();
		expect(host.getPortCount()).toBe(2);
		const localClient = new FramedPortClient(localPort);
		const localChangedVersions: number[] = [];
		localClient.onChanged((v) => localChangedVersions.push(v));

		const hello = await localClient.hello();
		expect(hello).toMatchObject({ version: "browser-0.2", proto: 2, pid: 0 });
		expect(created[0]!.received[1]).toEqual({ p: 2, m: { t: "hello", id: "h1" } });

		// Broadcast { t: "changed" } reaches BOTH external library tab port AND local loopback port
		created[0]!.emitMessage({ t: "changed", dataVersion: 42 });
		expect(host.getLastChanged()).toEqual({ t: "changed", dataVersion: 42 });
		expect(libraryTab.receivedFromHost.at(-1)).toEqual({ t: "changed", dataVersion: 42 });
		expect(localChangedVersions).toEqual([42]);

		// External port disconnect forwards { p: 1, gone: true }
		libraryTab.disconnectFromPage();
		expect(host.getPortCount()).toBe(1);
		expect(created[0]!.received.at(-1)).toEqual({ p: 1, gone: true });

		// Local port close forwards { p: 2, gone: true }
		localClient.close();
		expect(host.getPortCount()).toBe(0);
		expect(created[0]!.received.at(-1)).toEqual({ p: 2, gone: true });

		host.reset();
		expect(created[0]!.terminated).toBe(true);
		expect(connectListeners).toHaveLength(0);
	});

	test("handles worker failed messages, crashes (onerror), port teardown, and clean recovery", async () => {
		const created: FakeDbWorker[] = [];
		const connectListeners: Array<(port: PortLike) => void> = [];
		const host = new DirectBrowserDbHost({
			createWorker: (url, options) => {
				const w = new FakeDbWorker(url, options);
				// Worker 1 hangs on requests so we can verify in-flight request rejection on crash;
				// Worker 2 responds normally after recovery.
				attachStandardDbProtocol(w, { autoReply: created.length > 0 });
				created.push(w);
				return w;
			},
		});

		const runtime = {
			id: FIREFOX_EXT_ID,
			onConnect: {
				addListener: (cb: (port: PortLike) => void) => connectListeners.push(cb),
				removeListener: (cb: (port: PortLike) => void) => {
					const idx = connectListeners.indexOf(cb);
					if (idx >= 0) connectListeners.splice(idx, 1);
				},
			},
		};

		const workerUrl = `moz-extension://${FIREFOX_UUID}/library/db-worker.js`;
		await host.ensureStarted(workerUrl, runtime);

		// Worker can report a structured failed message
		created[0]!.emitMessage({ t: "failed", error: "OPFS pool temporarily locked" });
		expect(host.getState()).toEqual({ t: "failed", error: "OPFS pool temporarily locked" });

		const extPort = createMockExternalPort(BROWSER_DB_PORT_NAME, { id: FIREFOX_EXT_ID });
		connectListeners[0]!(extPort.hostPort);

		const localPort = host.connectLocalPort();
		const client = new FramedPortClient(localPort);
		let clientDisconnected = false;
		client.onDisconnect(() => {
			clientDisconnected = true;
		});

		const pendingHello = client.hello();

		// Crash worker #1 via onerror
		created[0]!.emitError({ message: "WASM memory exhausted" });

		await expect(pendingHello).rejects.toThrow(/Port disconnected/i);
		expect(clientDisconnected).toBe(true);
		expect(extPort.disconnectedByHost).toBe(true);
		expect(host.isActive()).toBe(false);
		expect(host.getPortCount()).toBe(0);
		expect(host.getState()).toEqual({ t: "failed", error: "WASM memory exhausted" });
		expect(created[0]!.terminated).toBe(true);
		expect(() => localPort.postMessage({ t: "hello", id: "after-crash" })).toThrow(/disconnected/i);

		// Recovery: calling ensureStarted() spawns a fresh worker #2 and re-enables both ports
		await host.ensureStarted(workerUrl, runtime);
		expect(created).toHaveLength(2);
		expect(host.isActive()).toBe(true);
		expect(host.getState()).toEqual({ t: "starting" });

		const recoveredClient = new FramedPortClient(host.connectLocalPort());
		const helloReply = await recoveredClient.hello();
		expect(helloReply).toMatchObject({ version: "browser-0.2", proto: 2 });

		const extPort2 = createMockExternalPort(BROWSER_DB_PORT_NAME, { id: FIREFOX_EXT_ID });
		connectListeners[0]!(extPort2.hostPort);
		extPort2.sendFromPage({ t: "hello", id: "ext-recovered" });
		expect(extPort2.receivedFromHost[0]).toMatchObject({ t: "hello", id: "ext-recovered" });

		recoveredClient.close();
		host.reset();
	});
});

describe("background.ts — native Firefox MV3 direct Browser-DB integration", () => {
	test("starts direct Worker host lazily via { zincEnsureDb: true } from moz-extension:// and bridges library.html + ZincTransport", async () => {
		const workers: FakeDbWorker[] = [];
		class MockGlobalWorker extends FakeDbWorker {
			constructor(url: string, options?: { type?: "module" | "classic" }) {
				super(url, options);
				attachStandardDbProtocol(this, {
					collections: [{ key: "COL_FX", name: "Firefox Library", parentKey: null }],
					savedItem: { key: "SAVED_FX", title: "Firefox Standalone Paper", itemType: "journalArticle" },
				});
				workers.push(this);
			}
		}
		globalThis.Worker = MockGlobalWorker as unknown as typeof Worker;

		expect(hasOffscreenApi()).toBe(false);
		expect(canHostDirectWorker()).toBe(true);
		expect(canUseDirectBrowserDb()).toBe(true);
		expect(directBrowserDbHost.isActive()).toBe(false);
		expect(workers).toHaveLength(0);

		// 1. library/library.html under moz-extension:// sends { zincEnsureDb: true } (concurrently)
		const librarySender: ChromeMessageSender = {
			id: FIREFOX_EXT_ID,
			url: `moz-extension://${FIREFOX_UUID}/library/library.html?mode=browser`,
		};
		const [r1, r2] = await Promise.all([
			firefox.dispatchMessage({ zincEnsureDb: true }, librarySender),
			firefox.dispatchMessage({ zincEnsureDb: true }, librarySender),
		]);
		expect(r1).toEqual({ handled: true, response: { ok: true } });
		expect(r2).toEqual({ handled: true, response: { ok: true } });
		expect(workers).toHaveLength(1);
		expect(workers[0]!.url).toBe(`moz-extension://${FIREFOX_UUID}/library/db-worker.js`);
		expect(workers[0]!.options).toEqual({ type: "module" });
		expect(directBrowserDbHost.isActive()).toBe(true);
		expect(firefox.connectListeners).toHaveLength(1);

		// 2. library/library.html connects via runtime.connect({ name: "zinc-db" })
		const libraryPort = createMockExternalPort(BROWSER_DB_PORT_NAME, librarySender);
		firefox.emitIncomingConnect(libraryPort.hostPort);
		libraryPort.sendFromPage({ t: "hello", id: "lib-hello" });
		expect(libraryPort.receivedFromHost[0]).toMatchObject({
			t: "hello",
			id: "lib-hello",
			version: "browser-0.2",
		});

		// 3. Background ZincTransport (mode: "browser") uses local loopback port without calling runtime.connect()
		await saveSettings({ mode: "browser" });
		firefox.tabsById.set(101, {
			id: 101,
			url: "https://example.org/firefox-article",
			title: "Firefox Standalone Paper",
		});

		const stateRes = await firefox.dispatchMessage({ type: "zinc:getState", tabId: 101 });
		expect(stateRes.handled).toBe(true);
		expect(stateRes.response).toMatchObject({
			ok: true,
			mode: "browser",
			desktopVersion: "browser-0.2",
			collections: [{ key: "COL_FX", name: "Firefox Library" }],
		});
		// Prove background ZincTransport never attempted self-connect via chrome.runtime.connect()
		expect(firefox.runtimeConnectCalls).toBe(0);

		// 4. Saving a page writes through the worker and broadcasts { t: "changed" } to library.html
		const saveRes = await firefox.dispatchMessage({
			type: "zinc:saveCurrentTab",
			tabId: 101,
			includePdf: false,
			fromPopup: true,
		});
		expect(saveRes.handled).toBe(true);
		expect(saveRes.response).toMatchObject({
			ok: true,
			key: "SAVED_FX",
			title: "Firefox Standalone Paper",
			mode: "browser",
		});
		expect(libraryPort.receivedFromHost.at(-1)).toEqual({ t: "changed", dataVersion: 2 });
		expect(firefox.runtimeConnectCalls).toBe(0);
	});

	test("recovers ZincTransport in Firefox after a background worker crash", async () => {
		const workers: FakeDbWorker[] = [];
		directBrowserDbHost.setWorkerFactory((url, options) => {
			const w = new FakeDbWorker(url, options);
			attachStandardDbProtocol(w, {
				collections: [{ key: `COL_${workers.length + 1}`, name: `Run ${workers.length + 1}`, parentKey: null }],
			});
			workers.push(w);
			return w;
		});

		await saveSettings({ mode: "browser" });
		firefox.tabsById.set(202, {
			id: 202,
			url: "https://example.org/recovery",
			title: "Recovery Paper",
		});

		const first = await firefox.dispatchMessage({ type: "zinc:getState", tabId: 202 });
		expect(first.response).toMatchObject({
			ok: true,
			mode: "browser",
			collections: [{ key: "COL_1", name: "Run 1" }],
		});
		expect(workers).toHaveLength(1);

		// Crash worker #1; transport's cached loopback client must disconnect cleanly
		workers[0]!.emitError({ message: "Worker crashed" });
		expect(directBrowserDbHost.isActive()).toBe(false);

		// Next request triggers ensureOffscreenDocument() -> spawns worker #2 and succeeds
		const second = await firefox.dispatchMessage({ type: "zinc:getState", tabId: 202 });
		expect(second.response).toMatchObject({
			ok: true,
			mode: "browser",
			collections: [{ key: "COL_2", name: "Run 2" }],
		});
		expect(workers).toHaveLength(2);
		expect(firefox.runtimeConnectCalls).toBe(0);
	});

	test("falls back to runtime.connect() in Chromium when chrome.offscreen is present", async () => {
		let offscreenCreated = 0;
		Object.defineProperty(globalThis.chrome, "offscreen", {
			configurable: true,
			value: {
				hasDocument: async () => offscreenCreated > 0,
				createDocument: async () => {
					offscreenCreated++;
				},
			},
		});

		expect(hasOffscreenApi()).toBe(true);
		expect(canUseDirectBrowserDb()).toBe(false);

		await ensureOffscreenDocument();
		expect(offscreenCreated).toBe(1);
		expect(directBrowserDbHost.isActive()).toBe(false);

		// Because direct host is not active, connectBrowserDbPort delegates to runtime.connect()
		expect(() => connectBrowserDbPort()).toThrow(/cannot runtime\.connect/i);
		expect(firefox.runtimeConnectCalls).toBe(1);
	});

	test("trusts moz-extension:// senders for storage proxy identically to chrome-extension://", async () => {
		const mozOffscreenSender: ChromeMessageSender = {
			id: FIREFOX_EXT_ID,
			url: `moz-extension://${FIREFOX_UUID}/library/offscreen.html`,
		};
		const mozLibrarySender: ChromeMessageSender = {
			id: FIREFOX_EXT_ID,
			url: `moz-extension://${FIREFOX_UUID}/library/library.html`,
		};

		expect(
			(
				await firefox.dispatchMessage(
					{ zincStorage: { op: "set", name: "zincZoteroApiKey", value: "fx-key" } },
					mozOffscreenSender,
				)
			).response,
		).toEqual({ ok: true });
		expect(
			(
				await firefox.dispatchMessage(
					{ zincStorage: { op: "get", name: "zincZoteroApiKey" } },
					mozOffscreenSender,
				)
			).response,
		).toEqual({ ok: true, value: "fx-key" });

		// library.html is still refused for secret storage proxy
		expect(
			(
				await firefox.dispatchMessage(
					{ zincStorage: { op: "get", name: "zincZoteroApiKey" } },
					mozLibrarySender,
				)
			).response,
		).toEqual({ ok: false, error: "refused" });
	});

	test("fails gracefully with a clear error when neither chrome.offscreen nor Worker exists", async () => {
		globalThis.Worker = undefined as unknown as typeof Worker;

		expect(hasOffscreenApi()).toBe(false);
		expect(canHostDirectWorker()).toBe(false);
		expect(canUseDirectBrowserDb()).toBe(false);

		await expect(ensureOffscreenDocument()).rejects.toThrow(/Offscreen API is not available/i);

		const reply = await firefox.dispatchMessage({ zincEnsureDb: true });
		expect(reply.handled).toBe(true);
		expect(reply.response).toMatchObject({
			ok: false,
			error: expect.stringMatching(/Offscreen API is not available/i),
		});
	});
});
