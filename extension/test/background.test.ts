// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import {
	directBrowserDbHost,
	ensureOffscreenDocument,
	hasOffscreenApi,
	installBackgroundListeners,
	loadRecentSaves,
	loadSettings,
	recordRecentSave,
	sanitizeFavIconUrl,
	saveSettings,
	transport,
} from "../src/background.ts";
import { setTranslatorJsRunner } from "../src/translators.ts";
import {
	DEFAULT_SETTINGS,
	MAX_RECENT_SAVES,
	STORAGE_KEY_RECENT_SAVES,
	STORAGE_KEY_SETTINGS,
	STORAGE_KEY_TRANSLATOR_CACHE,
	type ChromeApi,
	type ChromeContextMenuInfo,
	type ChromeMessageSender,
	type ChromeTab,
} from "../src/types.ts";

type OnMessageListener = (
	message: unknown,
	sender: ChromeMessageSender,
	sendResponse: (response?: unknown) => void,
) => boolean | void;

interface MockChromeHarness {
	chrome: ChromeApi;
	storageData: Record<string, unknown>;
	messageListeners: OnMessageListener[];
	installedListeners: Array<(details: { reason: string }) => void>;
	contextMenuClickListeners: Array<(info: ChromeContextMenuInfo, tab?: ChromeTab) => void>;
	createdMenus: Array<{ id: string; title: string; contexts: string[] }>;
	badgeCalls: Array<{ fn: string; details: Record<string, unknown> }>;
	tabMessages: Array<{ tabId: number; message: unknown }>;
	createdTabs: Array<{ url: string; active?: boolean }>;
	updatedTabs: Array<{ tabId: number; props: { active?: boolean; url?: string } }>;
	updatedWindows: Array<{ windowId: number; info: { focused?: boolean } }>;
	offscreenState: {
		available: boolean;
		hasDoc: boolean;
		createCalls: number;
		createImpl?: () => Promise<void>;
	};
	tabsById: Map<number, ChromeTab>;
	activeTab?: ChromeTab;
	libraryTabs: ChromeTab[];
	scriptInjectSucceeds: boolean;
	captureResponse?: { ok: boolean; page?: unknown };
	dispatchMessage(
		msg: unknown,
		sender?: ChromeMessageSender,
	): Promise<{ handled: boolean; response: unknown }>;
}

const EXT_ID = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

function createMockChrome(): MockChromeHarness {
	const storageData: Record<string, unknown> = {};
	const messageListeners: OnMessageListener[] = [];
	const installedListeners: Array<(details: { reason: string }) => void> = [];
	const contextMenuClickListeners: Array<(info: ChromeContextMenuInfo, tab?: ChromeTab) => void> =
		[];
	const createdMenus: Array<{ id: string; title: string; contexts: string[] }> = [];
	const badgeCalls: Array<{ fn: string; details: Record<string, unknown> }> = [];
	const tabMessages: Array<{ tabId: number; message: unknown }> = [];
	const createdTabs: Array<{ url: string; active?: boolean }> = [];
	const updatedTabs: Array<{ tabId: number; props: { active?: boolean; url?: string } }> = [];
	const updatedWindows: Array<{ windowId: number; info: { focused?: boolean } }> = [];
	const tabsById = new Map<number, ChromeTab>();

	const harness: MockChromeHarness = {
		chrome: undefined as unknown as ChromeApi,
		storageData,
		messageListeners,
		installedListeners,
		contextMenuClickListeners,
		createdMenus,
		badgeCalls,
		tabMessages,
		createdTabs,
		updatedTabs,
		updatedWindows,
		offscreenState: {
			available: true,
			hasDoc: false,
			createCalls: 0,
		},
		tabsById,
		activeTab: undefined,
		libraryTabs: [],
		scriptInjectSucceeds: true,
		captureResponse: undefined,
		dispatchMessage(msg: unknown, sender: ChromeMessageSender = { id: EXT_ID }) {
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
	};

	const api: ChromeApi = {
		runtime: {
			id: EXT_ID,
			getURL: (path: string) => `chrome-extension://${EXT_ID}/${path.replace(/^\/+/, "")}`,
			connect: () => {
				throw new Error("connect not mocked");
			},
			connectNative: () => {
				throw new Error("connectNative not mocked");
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
				addListener: (cb) => {
					installedListeners.push(cb);
				},
				removeListener: () => { },
			},
		},
		storage: {
			local: {
				async get(keys) {
					if (typeof keys === "string") {
						return { [keys]: storageData[keys] };
					}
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
		get offscreen() {
			if (!harness.offscreenState.available) return undefined;
			return {
				hasDocument: async () => harness.offscreenState.hasDoc,
				createDocument: async () => {
					harness.offscreenState.createCalls++;
					if (harness.offscreenState.createImpl) {
						await harness.offscreenState.createImpl();
						return;
					}
					harness.offscreenState.hasDoc = true;
				},
			};
		},
		tabs: {
			async query(q) {
				if (q.url) return harness.libraryTabs;
				return harness.activeTab ? [harness.activeTab] : [];
			},
			async get(tabId) {
				const found = tabsById.get(tabId);
				if (!found) throw new Error(`No tab ${tabId}`);
				return found;
			},
			async create(props) {
				createdTabs.push(props);
				return { id: 777, url: props.url, active: props.active };
			},
			async update(tabId, props) {
				updatedTabs.push({ tabId, props });
				return { id: tabId, active: props.active };
			},
			async sendMessage(tabId, message) {
				tabMessages.push({ tabId, message });
				const m = message as { type?: string };
				if (m.type === "zinc:capturePage") {
					if (harness.captureResponse) return harness.captureResponse as never;
					throw new Error("no capture response");
				}
				return { ok: true } as never;
			},
		},
		windows: {
			async update(windowId, info) {
				updatedWindows.push({ windowId, info });
				return {};
			},
		},
		scripting: {
			async executeScript() {
				if (!harness.scriptInjectSucceeds) {
					throw new Error("Cannot access contents of url");
				}
				return [{}];
			},
		},
		contextMenus: {
			removeAll(cb) {
				createdMenus.length = 0;
				cb?.();
			},
			create(props) {
				createdMenus.push(props);
			},
			onClicked: {
				addListener: (cb) => {
					contextMenuClickListeners.push(cb);
				},
				removeListener: () => { },
			},
		},
		action: {
			setIcon(details) {
				badgeCalls.push({ fn: "setIcon", details });
			},
			setTitle(details) {
				badgeCalls.push({ fn: "setTitle", details });
			},
			setBadgeText(details) {
				badgeCalls.push({ fn: "setBadgeText", details });
			},
			setBadgeBackgroundColor(details) {
				badgeCalls.push({ fn: "setBadgeBackgroundColor", details });
			},
			setBadgeTextColor(details) {
				badgeCalls.push({ fn: "setBadgeTextColor", details });
			},
		},
	};

	harness.chrome = api;
	return harness;
}

function jsonResp(body: unknown, status = 200): Response {
	return new Response(JSON.stringify(body), {
		status,
		headers: { "Content-Type": "application/json" },
	});
}

const originalChrome = globalThis.chrome;
const originalFetch = globalThis.fetch;
const originalWorker = globalThis.Worker;
let mock: MockChromeHarness;

beforeEach(() => {
	mock = createMockChrome();
	globalThis.chrome = mock.chrome;
	installBackgroundListeners();
});

afterEach(() => {
	setTranslatorJsRunner(null);
	directBrowserDbHost.reset();
	directBrowserDbHost.setWorkerFactory(undefined);
	transport.dispose();
	globalThis.chrome = originalChrome;
	globalThis.fetch = originalFetch;
	globalThis.Worker = originalWorker;
});

describe("background.ts — offscreen lifecycle, settings sanitization, and recent saves", () => {
	test("ensureOffscreenDocument skips when present, deduplicates concurrent calls, and handles races", async () => {
		let release!: () => void;
		mock.offscreenState.createImpl = () =>
			new Promise<void>((res) => {
				release = () => {
					mock.offscreenState.hasDoc = true;
					res();
				};
			});

		const p1 = ensureOffscreenDocument();
		const p2 = ensureOffscreenDocument();
		await Promise.resolve();
		release();
		await Promise.all([p1, p2]);
		expect(mock.offscreenState.createCalls).toBe(1);

		// Already exists -> no additional call
		await ensureOffscreenDocument();
		expect(mock.offscreenState.createCalls).toBe(1);

		// Swallows "single offscreen document" race error
		mock.offscreenState.hasDoc = false;
		mock.offscreenState.createImpl = async () => {
			throw new Error("Only a single offscreen document may be created.");
		};
		await expect(ensureOffscreenDocument()).resolves.toBeUndefined();

		// Propagates unexpected errors
		mock.offscreenState.createImpl = async () => {
			throw new Error("Disk full");
		};
		await expect(ensureOffscreenDocument()).rejects.toThrow("Disk full");

		// Throws when neither offscreen API nor background Worker is available
		mock.offscreenState.available = false;
		globalThis.Worker = undefined as unknown as typeof Worker;
		await expect(ensureOffscreenDocument()).rejects.toThrow("Offscreen API is not available");
	});

	test("loadSettings & saveSettings sanitize corrupt stored data and merge patches", async () => {
		// Empty storage -> defaults
		expect(await loadSettings()).toEqual(DEFAULT_SETTINGS);

		// Corrupt stored data falls back safely per field
		mock.storageData[STORAGE_KEY_SETTINGS] = {
			mode: "bogus",
			desktopPort: 99999,
			nativeHostName: "   ",
			defaultCollectionKey: "  COL9  ",
			autoAttachPdf: "yes",
			showPageToast: false,
			autoDownloadTranslators: "always",
			gdocsSidebarEnabled: "no",
			gdocsTheme: "neon",
			citeEngine: "pandoc",
			citeStyle: "   ",
		};
		expect(await loadSettings()).toEqual({
			mode: DEFAULT_SETTINGS.mode,
			desktopPort: DEFAULT_SETTINGS.desktopPort,
			nativeHostName: DEFAULT_SETTINGS.nativeHostName,
			defaultCollectionKey: "COL9",
			autoAttachPdf: DEFAULT_SETTINGS.autoAttachPdf,
			showPageToast: false,
			autoDownloadTranslators: false,
			gdocsSidebarEnabled: DEFAULT_SETTINGS.gdocsSidebarEnabled,
			gdocsTheme: DEFAULT_SETTINGS.gdocsTheme,
			citeEngine: DEFAULT_SETTINGS.citeEngine,
			citeStyle: DEFAULT_SETTINGS.citeStyle,
		});

		const updated = await saveSettings({
			mode: "desktop",
			desktopPort: 24000,
			autoDownloadTranslators: true,
		});
		expect(updated.mode).toBe("desktop");
		expect(updated.desktopPort).toBe(24000);
		expect(updated.defaultCollectionKey).toBe("COL9");
		expect(updated.autoDownloadTranslators).toBe(true);
		expect((await loadSettings()).desktopPort).toBe(24000);
		expect((await loadSettings()).autoDownloadTranslators).toBe(true);

		// Legacy default native host name migrates seamlessly while custom names stay intact
		mock.storageData[STORAGE_KEY_SETTINGS] = {
			nativeHostName: "com.zotero_next.connector_host",
		};
		expect((await loadSettings()).nativeHostName).toBe("org.zinc.connector_host");

		mock.storageData[STORAGE_KEY_SETTINGS] = {
			nativeHostName: "org.example.custom_host",
		};
		expect((await loadSettings()).nativeHostName).toBe("org.example.custom_host");
	});

	test("recordRecentSave deduplicates by key and caps at MAX_RECENT_SAVES", async () => {
		for (let i = 0; i < MAX_RECENT_SAVES + 3; i++) {
			await recordRecentSave({
				key: `K${i}`,
				title: `Item ${i}`,
				mode: "desktop",
				savedAt: 1000 + i,
			});
		}

		let list = await loadRecentSaves();
		expect(list).toHaveLength(MAX_RECENT_SAVES);
		expect(list[0]!.key).toBe(`K${MAX_RECENT_SAVES + 2}`);

		// Re-recording an existing key moves it to the front without duplicating
		await recordRecentSave({
			key: "K10",
			title: "Item 10 Updated",
			mode: "desktop",
			savedAt: 9999,
		});
		list = await loadRecentSaves();
		expect(list).toHaveLength(MAX_RECENT_SAVES);
		expect(list[0]!.key).toBe("K10");
		expect(list[0]!.title).toBe("Item 10 Updated");
		expect(list.filter((x) => x.key === "K10")).toHaveLength(1);
	});
});

describe("background.ts — service worker message routing & storage proxy security", () => {
	test("ignores foreign extension senders and unknown message payloads", async () => {
		const foreign = await mock.dispatchMessage(
			{ type: "zinc:getSettings" },
			{ id: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" },
		);
		expect(foreign.handled).toBe(false);

		const nonObject = await mock.dispatchMessage("hello");
		expect(nonObject.handled).toBe(false);

		const unknown = await mock.dispatchMessage({ type: "zinc:doesNotExist" });
		expect(unknown.handled).toBe(false);
	});

	test("handles { zincEnsureDb: true } contract message", async () => {
		const ok = await mock.dispatchMessage({ zincEnsureDb: true });
		expect(ok).toEqual({ handled: true, response: { ok: true } });
		expect(mock.offscreenState.createCalls).toBe(1);

		mock.offscreenState.available = false;
		globalThis.Worker = undefined as unknown as typeof Worker;
		const fail = await mock.dispatchMessage({ zincEnsureDb: true });
		expect(fail.handled).toBe(true);
		expect(fail.response).toMatchObject({ ok: false });
	});

	test("enforces strict offscreen-only allowlist on { zincStorage } proxy", async () => {
		const offscreenSender: ChromeMessageSender = {
			id: EXT_ID,
			url: `chrome-extension://${EXT_ID}/library/offscreen.html?v=1`,
		};
		const popupSender: ChromeMessageSender = {
			id: EXT_ID,
			url: `chrome-extension://${EXT_ID}/popup/popup.html`,
		};

		// Offscreen can set/get/remove zincZoteroApiKey
		expect(
			(await mock.dispatchMessage(
				{ zincStorage: { op: "set", name: "zincZoteroApiKey", value: "secret-key" } },
				offscreenSender,
			)).response,
		).toEqual({ ok: true });
		expect(
			(await mock.dispatchMessage(
				{ zincStorage: { op: "get", name: "zincZoteroApiKey" } },
				offscreenSender,
			)).response,
		).toEqual({ ok: true, value: "secret-key" });
		expect(
			(await mock.dispatchMessage(
				{ zincStorage: { op: "remove", name: "zincZoteroApiKey" } },
				offscreenSender,
			)).response,
		).toEqual({ ok: true });

		// zincTestZoteroApiBase is read-only
		mock.storageData.zincTestZoteroApiBase = "http://127.0.0.1:9999";
		expect(
			(await mock.dispatchMessage(
				{ zincStorage: { op: "get", name: "zincTestZoteroApiBase" } },
				offscreenSender,
			)).response,
		).toEqual({ ok: true, value: "http://127.0.0.1:9999" });
		expect(
			(await mock.dispatchMessage(
				{ zincStorage: { op: "set", name: "zincTestZoteroApiBase", value: "evil" } },
				offscreenSender,
			)).response,
		).toEqual({ ok: false, error: "refused" });

		// Non-allowlisted key or non-offscreen sender is refused
		expect(
			(await mock.dispatchMessage(
				{ zincStorage: { op: "get", name: STORAGE_KEY_SETTINGS } },
				offscreenSender,
			)).response,
		).toEqual({ ok: false, error: "refused" });
		expect(
			(await mock.dispatchMessage(
				{ zincStorage: { op: "get", name: "zincZoteroApiKey" } },
				popupSender,
			)).response,
		).toEqual({ ok: false, error: "refused" });
	});

	test("routes zinc:getSettings, zinc:saveSettings, and zinc:openLibrary", async () => {
		const saved = await mock.dispatchMessage({
			type: "zinc:saveSettings",
			settings: { mode: "desktop", desktopPort: 23120 },
		});
		expect(saved.response).toMatchObject({
			ok: true,
			settings: { mode: "desktop", desktopPort: 23120 },
		});

		const fetched = await mock.dispatchMessage({ type: "zinc:getSettings" });
		expect(fetched.response).toMatchObject({
			ok: true,
			settings: { mode: "desktop", desktopPort: 23120 },
		});

		// Opens new library tab when none exists
		const openNew = await mock.dispatchMessage({ type: "zinc:openLibrary" });
		expect(openNew.response).toEqual({ ok: true, tabId: 777 });
		expect(mock.createdTabs[0]?.url).toBe(`chrome-extension://${EXT_ID}/library/library.html`);

		// Focuses existing library tab and window when already open
		mock.libraryTabs = [
			{ id: 42, windowId: 9, url: `chrome-extension://${EXT_ID}/library/library.html` },
		];
		const focusExisting = await mock.dispatchMessage({ type: "zinc:openLibrary" });
		expect(focusExisting.response).toEqual({ ok: true, tabId: 42 });
		expect(mock.updatedTabs).toEqual([{ tabId: 42, props: { active: true } }]);
		expect(mock.updatedWindows).toEqual([{ windowId: 9, info: { focused: true } }]);
	});

	test("zinc:openLibrary with itemKey deep-links new tabs, live-reveals open tabs, and falls back to hash update", async () => {
		const baseUrl = `chrome-extension://${EXT_ID}/library/library.html`;

		// 1. Desktop/auto mode with no open tab -> creates ?item=ABCD1234
		await saveSettings({ mode: "desktop", desktopPort: 23120 });
		const newDesktop = await mock.dispatchMessage({
			type: "zinc:openLibrary",
			itemKey: "ABCD1234",
		});
		expect(newDesktop.response).toEqual({ ok: true, tabId: 777 });
		expect(mock.createdTabs.at(-1)).toEqual({
			url: `${baseUrl}?item=ABCD1234`,
			active: true,
		});

		// 2. Browser mode with no open tab -> creates ?mode=browser&item=ABCD1234
		await saveSettings({ mode: "browser" });
		const newBrowser = await mock.dispatchMessage({
			type: "zinc:openLibrary",
			itemKey: "  ABCD1234  ",
		});
		expect(newBrowser.response).toEqual({ ok: true, tabId: 777 });
		expect(mock.createdTabs.at(-1)).toEqual({
			url: `${baseUrl}?mode=browser&item=ABCD1234`,
			active: true,
		});

		// 3. Existing matching library tab -> focuses tab/window and sends zinc:revealInWeb without reload
		mock.libraryTabs = [{ id: 51, windowId: 12, url: `${baseUrl}?mode=browser` }];
		mock.updatedTabs.length = 0;
		mock.updatedWindows.length = 0;
		mock.tabMessages.length = 0;
		const liveReveal = await mock.dispatchMessage({
			type: "zinc:openLibrary",
			itemKey: "ABCD1234",
		});
		expect(liveReveal.response).toEqual({ ok: true, tabId: 51 });
		expect(mock.updatedTabs).toEqual([{ tabId: 51, props: { active: true } }]);
		expect(mock.updatedWindows).toEqual([{ windowId: 12, info: { focused: true } }]);
		expect(mock.tabMessages).toEqual([
			{ tabId: 51, message: { type: "zinc:revealInWeb", itemKey: "ABCD1234" } },
		]);

		// 4. Existing tab when tabs.sendMessage fails -> falls back to #item=ABCD1234 hash update
		mock.updatedTabs.length = 0;
		mock.updatedWindows.length = 0;
		mock.chrome.tabs.sendMessage = async () => {
			throw new Error("Receiving end does not exist");
		};
		const hashFallback = await mock.dispatchMessage({
			type: "zinc:openLibrary",
			itemKey: "ABCD1234",
		});
		expect(hashFallback.response).toEqual({ ok: true, tabId: 51 });
		expect(mock.updatedTabs).toEqual([
			{ tabId: 51, props: { active: true } },
			{ tabId: 51, props: { url: `${baseUrl}?mode=browser#item=ABCD1234`, active: true } },
		]);
		expect(mock.updatedWindows).toEqual([{ windowId: 12, info: { focused: true } }]);

		// 5. Mode mismatch on existing tab -> updates URL with expected mode and item query param
		await saveSettings({ mode: "desktop" });
		mock.updatedTabs.length = 0;
		mock.updatedWindows.length = 0;
		const modeSwitch = await mock.dispatchMessage({
			type: "zinc:openLibrary",
			itemKey: "ABCD1234",
		});
		expect(modeSwitch.response).toEqual({ ok: true, tabId: 51 });
		expect(mock.updatedTabs).toEqual([
			{ tabId: 51, props: { active: true, url: `${baseUrl}?item=ABCD1234` } },
		]);
		expect(mock.updatedWindows).toEqual([{ windowId: 12, info: { focused: true } }]);
	});

	test("routes zinc:getState, zinc:saveCurrentTab (rejects internal URLs & saves valid pages), and zinc:saveIdentifier", async () => {
		await saveSettings({ mode: "desktop", desktopPort: 23120 });

		// Mirrors production Desktop `connector_server.rs` (404 on /api/health, 200 on /connector/ping,
		// 201 on /api/add/url insert, 200 on /api/add/identifier).
		globalThis.fetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url.endsWith("/api/health")) return jsonResp({ error: "not found", path: "/api/health" }, 404);
			if (url.endsWith("/connector/ping")) {
				return jsonResp({ zinc: true, version: "0.9.0", gpui: true }, 200);
			}
			if (url.endsWith("/api/collections")) {
				return jsonResp([{ key: "C1", name: "Reads", parentKey: null }]);
			}
			if (url.endsWith("/api/add/url")) {
				return jsonResp({ item: { data: { key: "SAVED1", title: "Clinical Study" } } }, 201);
			}
			if (url.endsWith("/api/add/identifier")) {
				return jsonResp(
					{
						added: [{ data: { key: "DOI1", title: "DOI Paper" } }],
						existing: [],
						failed: [],
					},
					200,
				);
			}
			return jsonResp({ error: "not found" }, 404);
		}) as typeof fetch;

		// Rejects browser internal page (chrome://)
		mock.tabsById.set(1, { id: 1, url: "chrome://extensions", title: "Extensions" });
		const badSave = await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 1 });
		expect(badSave.response).toEqual({
			ok: false,
			error: "Cannot save browser internal or empty pages.",
		});
		expect(
			mock.badgeCalls.some((c) => c.fn === "setBadgeText" && c.details.text === "!"),
		).toBe(true);

		// Saves a valid https tab via content script capture
		mock.tabsById.set(2, {
			id: 2,
			url: "https://journal.example/study.pdf",
			title: "Study PDF",
		});
		mock.activeTab = mock.tabsById.get(2);
		mock.scriptInjectSucceeds = false; // forces fallback to basic tab metadata (like built-in PDF viewer)

		const state = await mock.dispatchMessage({ type: "zinc:getState", tabId: 2 });
		expect(state.response).toMatchObject({
			ok: true,
			mode: "desktop",
			desktopVersion: "0.9.0",
			collections: [{ key: "C1", name: "Reads" }],
			activeTab: { id: 2, isPdf: true },
		});

		const saveOk = await mock.dispatchMessage({
			type: "zinc:saveCurrentTab",
			tabId: 2,
			collectionKey: "C1",
		});
		expect(saveOk.response).toMatchObject({
			ok: true,
			key: "SAVED1",
			title: "Clinical Study",
			mode: "desktop",
		});
		expect(
			mock.badgeCalls.some((c) => c.fn === "setBadgeText" && c.details.text === "✓"),
		).toBe(true);
		expect(mock.tabMessages.some((m) => (m.message as { status?: string }).status === "saving")).toBe(
			true,
		);
		expect(
			mock.tabMessages.some((m) => (m.message as { status?: string }).status === "success"),
		).toBe(true);

		// Saves an identifier and records it in recent saves
		const idSave = await mock.dispatchMessage({
			type: "zinc:saveIdentifier",
			identifier: "10.1038/s41586-020-2649-2",
		});
		expect(idSave.response).toMatchObject({
			ok: true,
			key: "DOI1",
			title: "DOI Paper",
			mode: "desktop",
		});

		const recents = await loadRecentSaves();
		expect(recents.map((r) => r.key)).toEqual(["DOI1", "SAVED1"]);
	});

	test("explicit My Library (collectionKey \"\") overrides the default collection; an omitted key inherits it", async () => {
		await saveSettings({ mode: "desktop", desktopPort: 23120, defaultCollectionKey: "C1" });

		const bodies: Array<{ path: string; body: Record<string, unknown> }> = [];
		globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url.endsWith("/api/health")) return jsonResp({ error: "not found" }, 404);
			if (url.endsWith("/connector/ping")) return jsonResp({ zinc: true, version: "0.9.0" }, 200);
			if (url.endsWith("/api/add/url") || url.endsWith("/api/add/identifier")) {
				bodies.push({
					path: new URL(url).pathname,
					body: JSON.parse(String(init?.body)) as Record<string, unknown>,
				});
				return url.endsWith("/api/add/url")
					? jsonResp({ item: { data: { key: "SAVED1", title: "Study" } } }, 201)
					: jsonResp({ added: [{ data: { key: "DOI1", title: "Paper" } }], existing: [], failed: [] });
			}
			return jsonResp({ error: "not found" }, 404);
		}) as typeof fetch;

		mock.tabsById.set(2, { id: 2, url: "https://journal.example/study", title: "Study" });
		mock.activeTab = mock.tabsById.get(2);
		mock.scriptInjectSucceeds = false;

		const savedCollectionOf = (path: string): unknown =>
			bodies.filter((b) => b.path === path).at(-1)?.body.collectionKey;

		// Popup chose "My Library": the empty string reaches the backend as no collection.
		await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 2, collectionKey: "" });
		expect(savedCollectionOf("/api/add/url")).toBeUndefined();
		await mock.dispatchMessage({ type: "zinc:saveIdentifier", identifier: "10.1000/a1", collectionKey: "" });
		expect(savedCollectionOf("/api/add/identifier")).toBeUndefined();

		// Context-menu / shortcut style saves omit the key and inherit the configured default.
		await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 2 });
		expect(savedCollectionOf("/api/add/url")).toBe("C1");
		await mock.dispatchMessage({ type: "zinc:saveIdentifier", identifier: "10.1000/a2" });
		expect(savedCollectionOf("/api/add/identifier")).toBe("C1");

		// A concrete popup selection wins over the default.
		await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 2, collectionKey: "C2" });
		expect(savedCollectionOf("/api/add/url")).toBe("C2");

		// The recent-save record shows "My Library" (no collection) for the explicit choice.
		const recents = await loadRecentSaves();
		expect(recents.find((r) => r.identifier === "10.1000/a1")?.collectionKey).toBeUndefined();
		expect(recents.find((r) => r.identifier === "10.1000/a2")?.collectionKey).toBe("C1");
	});

	test("zinc:saveCurrentTab surfaces whether the PDF was really attached in the result and the page toast", async () => {
		await saveSettings({ mode: "desktop", desktopPort: 23120 });

		let addUrlResponse: Record<string, unknown> = {};
		const addUrlBodies: Array<Record<string, unknown>> = [];
		globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url.endsWith("/api/health")) return jsonResp({ error: "not found" }, 404);
			if (url.endsWith("/connector/ping")) return jsonResp({ zinc: true, version: "0.9.0" }, 200);
			if (url.endsWith("/api/add/url")) {
				addUrlBodies.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
				return jsonResp(addUrlResponse, 201);
			}
			return jsonResp({ error: "not found" }, 404);
		}) as typeof fetch;

		mock.tabsById.set(2, { id: 2, url: "https://journal.example/study.pdf", title: "Study PDF" });
		mock.activeTab = mock.tabsById.get(2);
		mock.scriptInjectSucceeds = false;
		const lastToast = () =>
			mock.tabMessages
				.filter((m) => (m.message as { status?: string }).status === "success")
				.at(-1)?.message as { detail?: string } | undefined;

		addUrlResponse = {
			item: { data: { key: "SAVED1", title: "Study" } },
			pdfAttached: true,
			pdfAttachmentKey: "ATT1",
		};
		const attached = await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 2, includePdf: true });
		expect(attached.response).toMatchObject({ ok: true, pdfAttached: true });
		expect(addUrlBodies.at(-1)).toMatchObject({
			attachPdf: true,
			pdfUrl: "https://journal.example/study.pdf",
		});
		expect(lastToast()?.detail).toContain("PDF attached");

		addUrlResponse = {
			item: { data: { key: "SAVED2", title: "Study 2" } },
			pdfAttached: false,
			pdfError: "PDF download failed: not found (HTTP 404)",
		};
		const failed = await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 2, includePdf: true });
		// The browser-session retry runs after Desktop's attempt, so its error is the one reported.
		expect(failed.response).toMatchObject({
			ok: true,
			pdfAttached: false,
			pdfError: "PDF download failed (HTTP 404)",
		});
		expect(lastToast()?.detail).toContain("PDF not attached: PDF download failed");

		// Opting out of the PDF never asks Desktop to download one.
		addUrlResponse = { item: { data: { key: "SAVED3", title: "Study 3" } } };
		const optOut = await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 2, includePdf: false });
		expect(addUrlBodies.at(-1)).not.toHaveProperty("attachPdf");
		expect(addUrlBodies.at(-1)).not.toHaveProperty("pdfUrl");
		expect((optOut.response as { pdfError?: string }).pdfError).toBeUndefined();
	});

	test("registers 3 context menus on install and handles link & selection clicks", async () => {
		await saveSettings({ mode: "desktop", desktopPort: 23120 });

		const createDeferred = () => {
			let resolve!: () => void;
			const promise = new Promise<void>((r) => {
				resolve = r;
			});
			return { promise, resolve };
		};

		let linkFetchDone = createDeferred();
		let selectionFetchDone = createDeferred();
		let linkSavedDone = createDeferred();
		let selectionSavedDone = createDeferred();

		// Hook storage.local.set to deterministically await completion of fire-and-forget click handlers
		// after recordRecentSave() persists the saved key (no wall-clock setTimeout sleeps).
		const origStorageSet = mock.chrome.storage.local.set.bind(mock.chrome.storage.local);
		mock.chrome.storage.local.set = async (items) => {
			await origStorageSet(items);
			const recents = items[STORAGE_KEY_RECENT_SAVES] as Array<{ key?: string }> | undefined;
			if (Array.isArray(recents)) {
				if (recents.some((r) => r.key === "LINK1")) linkSavedDone.resolve();
				if (recents.some((r) => r.key === "SEL1")) selectionSavedDone.resolve();
			}
		};

		const calledPaths: string[] = [];
		globalThis.fetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			const path = new URL(url).pathname;
			calledPaths.push(path);
			if (path === "/api/health") return jsonResp({ error: "not found", path }, 404);
			if (path === "/connector/ping") {
				return jsonResp({ zinc: true, version: "0.9.0", gpui: true }, 200);
			}
			if (path === "/api/add/url") {
				linkFetchDone.resolve();
				return jsonResp({ item: { data: { key: "LINK1", title: "Linked Paper" } } }, 201);
			}
			if (path === "/api/add/identifier") {
				selectionFetchDone.resolve();
				return jsonResp(
					{
						added: [{ data: { key: "SEL1", title: "Selected DOI" } }],
						existing: [],
						failed: [],
					},
					200,
				);
			}
			return jsonResp({ error: "not found" }, 404);
		}) as typeof fetch;

		mock.installedListeners[mock.installedListeners.length - 1]!({ reason: "install" });
		expect(mock.createdMenus.map((m) => m.id)).toEqual([
			"zinc-save-page",
			"zinc-save-link",
			"zinc-save-selection",
		]);

		const clickHandler = mock.contextMenuClickListeners[mock.contextMenuClickListeners.length - 1]!;
		clickHandler(
			{ menuItemId: "zinc-save-link", linkUrl: "https://example.org/linked.pdf" },
			{ id: 10 },
		);
		await Promise.all([linkFetchDone.promise, linkSavedDone.promise]);
		expect(calledPaths).toContain("/connector/ping");
		expect(calledPaths).toContain("/api/add/url");

		clickHandler(
			{ menuItemId: "zinc-save-selection", selectionText: "10.1056/NEJMoa2034577" },
			{ id: 10 },
		);
		await Promise.all([selectionFetchDone.promise, selectionSavedDone.promise]);
		expect(calledPaths).toContain("/api/add/identifier");
		expect((await loadRecentSaves()).map((r) => r.key)).toEqual(["SEL1", "LINK1"]);
	});

	test("degrades gracefully without throwing TypeError when neither chrome.offscreen nor Worker is available", async () => {
		expect(hasOffscreenApi()).toBe(true);

		// Simulate an environment with neither chrome.offscreen nor background Worker
		mock.offscreenState.available = false;
		globalThis.Worker = undefined as unknown as typeof Worker;
		expect(hasOffscreenApi()).toBe(false);

		await expect(ensureOffscreenDocument()).rejects.toThrow(/Offscreen API is not available.*Firefox/i);

		const ensureReply = await mock.dispatchMessage({ zincEnsureDb: true });
		expect(ensureReply.handled).toBe(true);
		expect(ensureReply.response).toMatchObject({
			ok: false,
			error: expect.stringMatching(/Offscreen API is not available/i),
		});

		// Browser-only mode in Firefox reports offline cleanly instead of an uncaught TypeError
		await saveSettings({ mode: "browser" });
		mock.tabsById.set(55, {
			id: 55,
			url: "https://example.org/paper",
			title: "Firefox Paper",
		});
		const stateRes = await mock.dispatchMessage({ type: "zinc:getState", tabId: 55 });
		expect(stateRes.handled).toBe(true);
		expect(stateRes.response).toMatchObject({
			ok: true,
			mode: "offline",
			error: expect.stringMatching(/Offscreen API is not available/i),
		});

		const saveRes = await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 55 });
		expect(saveRes.handled).toBe(true);
		expect(saveRes.response).toMatchObject({
			ok: false,
			error: expect.stringMatching(/Offscreen API is not available/i),
		});

		// Partial/stubbed chrome.offscreen without createDocument also degrades cleanly
		Object.defineProperty(globalThis.chrome, "offscreen", {
			configurable: true,
			value: {},
		});
		expect(hasOffscreenApi()).toBe(false);
		await expect(ensureOffscreenDocument()).rejects.toThrow(/Offscreen API is not available/i);
	});

	test("handles opt-in on-demand translators on sparse webpage save and translator RPC actions", async () => {
		const bbcTranslatorJs = `{
			"translatorID": "bbc-news-id",
			"label": "BBC News",
			"target": "^https?://(?:www\\\\.)?bbc\\\\.(?:co\\\\.uk|com)/news/",
			"priority": 100,
			"translatorType": 4,
			"lastUpdated": "2026-01-01 00:00:00"
		}
		function detectWeb() { return "newspaperArticle"; }
		function doWeb(doc, url) {
			var item = new Zotero.Item("newspaperArticle");
			item.title = ZU.trimInternal(doc.querySelector("h1").textContent);
			item.creators.push(ZU.cleanAuthor("Jane Reporter", "author"));
			item.url = url;
			item.complete();
		}`;

		const requestedUrls: string[] = [];
		globalThis.fetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			requestedUrls.push(url);
			if (url.endsWith("/api/health")) return jsonResp({ error: "not found" }, 404);
			if (url.endsWith("/connector/ping")) {
				return jsonResp({ zinc: true, version: "0.9.0", gpui: true }, 200);
			}
			if (url.endsWith("/api/add/url")) {
				return jsonResp(
					{
						item: {
							data: {
								key: "WEBPAGE1",
								title: "BBC Sparse Story",
								itemType: "webpage",
							},
						},
					},
					201,
				);
			}
			if (url.startsWith("https://api.github.com/repos/zotero/translators/git/trees/")) {
				return jsonResp({
					sha: "abc1234567890",
					tree: [
						{ path: "BBC News.js", type: "blob", sha: "sha-bbc", size: bbcTranslatorJs.length },
						{ path: "Wikipedia.js", type: "blob", sha: "sha-wiki", size: 512 },
					],
				});
			}
			if (url.includes("raw.githubusercontent.com/zotero/translators/") && url.endsWith("BBC%20News.js")) {
				return new Response(bbcTranslatorJs, { status: 200 });
			}
			return jsonResp({ error: "not found" }, 404);
		}) as typeof fetch;

		mock.tabsById.set(99, {
			id: 99,
			url: "https://www.bbc.co.uk/news/articles/c12345",
			title: "BBC Sparse Story",
		});
		mock.captureResponse = {
			ok: true,
			page: {
				url: "https://www.bbc.co.uk/news/articles/c12345",
				title: "BBC Sparse Story",
				html: "<html><body><h1>BBC Enriched Headline</h1></body></html>",
				isPdf: false,
			},
		};

		// 1. Default autoDownloadTranslators=false -> NEVER hits GitHub
		await saveSettings({ mode: "desktop", desktopPort: 23120, autoDownloadTranslators: false });
		const optOutSave = await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 99 });
		expect(optOutSave.response).toMatchObject({ ok: true, key: "WEBPAGE1" });
		expect((optOutSave.response as { matchedTranslator?: unknown }).matchedTranslator).toBeUndefined();
		expect(requestedUrls.some((u) => u.includes("github"))).toBe(false);

		// 2. Opt-in autoDownloadTranslators=true -> fetches BBC News.js and executes it in QuickJS-WASM
		await saveSettings({ autoDownloadTranslators: true });
		const optInSave = await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 99 });
		expect(optInSave.response).toMatchObject({
			ok: true,
			key: "WEBPAGE1",
			title: "BBC Enriched Headline",
			itemType: "newspaperArticle",
			matchedTranslator: {
				id: "bbc-news-id",
				label: "BBC News",
				cached: true,
				executed: true,
				targetRuntime: "wasm",
				detectedType: "newspaperArticle",
				extractedItem: {
					itemType: "newspaperArticle",
					title: "BBC Enriched Headline",
					creators: [{ firstName: "Jane", lastName: "Reporter", creatorType: "author" }],
				},
			},
		});
		expect(mock.storageData[STORAGE_KEY_TRANSLATOR_CACHE]).toBeTruthy();
		expect(
			mock.tabMessages.some(
				(m) =>
					(m.message as { status?: string; detail?: string }).status === "success" &&
					String((m.message as { detail?: string }).detail).includes("Translator: BBC News"),
			),
		).toBe(true);

		// 3. Failed sandbox execution degrades cleanly to cached-translator fallback without failing save
		setTranslatorJsRunner(async () => ({ ok: false, error: "sandbox timeout" }));
		const fallbackSave = await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 99 });
		expect(fallbackSave.response).toMatchObject({
			ok: true,
			key: "WEBPAGE1",
			title: "BBC Sparse Story",
			matchedTranslator: {
				id: "bbc-news-id",
				label: "BBC News",
				cached: true,
				executed: false,
				targetRuntime: "desktop",
			},
		});
		expect(
			mock.tabMessages.some(
				(m) =>
					(m.message as { status?: string; detail?: string }).status === "success" &&
					String((m.message as { detail?: string }).detail).includes('Cached translator "BBC News"'),
			),
		).toBe(true);

		// 4. Pluggable runner override still works when explicitly registered
		let runnerCalledWith = "";
		setTranslatorJsRunner(async ({ translator }) => {
			runnerCalledWith = translator.header.label;
			return { ok: true, items: [{ itemType: "newspaperArticle", title: "Override Title" }] };
		});
		const hookSave = await mock.dispatchMessage({ type: "zinc:saveCurrentTab", tabId: 99 });
		expect(runnerCalledWith).toBe("BBC News");
		expect(hookSave.response).toMatchObject({
			ok: true,
			title: "Override Title",
			itemType: "newspaperArticle",
			matchedTranslator: {
				id: "bbc-news-id",
				label: "BBC News",
				cached: true,
				executed: true,
				targetRuntime: "wasm",
			},
		});

		// 4. Status, sync, and clearCache RPC routes
		const statusRes = await mock.dispatchMessage({ type: "zinc:getTranslatorStatus" });
		expect(statusRes.response).toMatchObject({
			ok: true,
			status: { installed: true, availableCount: 2, cachedCount: 1 },
		});

		const syncRes = await mock.dispatchMessage({ type: "zinc:syncTranslators", force: true });
		expect(syncRes.response).toMatchObject({
			ok: true,
			status: { installed: true, availableCount: 2, commitSha: "abc1234567890" },
		});

		const clearRes = await mock.dispatchMessage({ type: "zinc:clearTranslatorCache" });
		expect(clearRes.response).toMatchObject({
			ok: true,
			status: { installed: false, availableCount: 0, cachedCount: 0 },
		});
		expect(mock.storageData[STORAGE_KEY_TRANSLATOR_CACHE]).toBeUndefined();
	});

	test("updates toolbar icon and tooltip dynamically on zinc:pageDetected and surfaces detection in zinc:getState", async () => {
		const tabUrl = "https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(25)00001-X/fulltext";
		mock.tabsById.set(77, { id: 77, url: tabUrl, title: "Lancet Study" });

		const res = await mock.dispatchMessage(
			{
				type: "zinc:pageDetected",
				url: tabUrl,
				itemType: "journalArticle",
				iconKey: "article",
				label: "Journal Article",
				isPdf: false,
				hasPdf: true,
			},
			{ id: EXT_ID, tab: { id: 77, url: tabUrl } },
		);
		expect(res.response).toEqual({ ok: true, iconKey: "article" });

		const iconCall = mock.badgeCalls.find((c) => c.fn === "setIcon");
		const titleCall = mock.badgeCalls.find((c) => c.fn === "setTitle");
		expect(iconCall?.details).toEqual({
			tabId: 77,
			path: { "16": "assets/types/article-16.png", "32": "assets/types/article-32.png" },
		});
		expect(titleCall?.details).toEqual({
			tabId: 77,
			title: "Save to Zinc (Journal Article + PDF)",
		});

		await saveSettings({ mode: "desktop", desktopPort: 23120 });
		globalThis.fetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url.endsWith("/api/health")) return jsonResp({ ok: true, version: "0.4.12" }, 200);
			if (url.endsWith("/api/collections")) return jsonResp([], 200);
			return jsonResp({ error: "not found" }, 404);
		}) as typeof fetch;

		const stateRes = await mock.dispatchMessage({ type: "zinc:getState", tabId: 77 });
		expect(stateRes.response).toMatchObject({
			ok: true,
			activeTab: {
				id: 77,
				url: tabUrl,
				detectedItemType: "journalArticle",
				detectedLabel: "Journal Article",
				hasPdf: true,
			},
		});
	});
});

describe("background.ts — in-library state, popup toast suppression, and browser-session PDF capture", () => {
	const PDF_URL = "https://journal.example/study.pdf";
	const PDF_BYTES = new TextEncoder().encode("%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF");
	const stubbed = [
		"lookupExistingItem",
		"attachPdfBytes",
		"openAttachment",
		"revealItem",
	] as const;

	interface LibraryStubs {
		lookupExistingItem?: (settings: unknown, query: Record<string, string>) => Promise<unknown>;
		attachPdfBytes?: (
			settings: unknown,
			parentKey: string,
			pdf: { filename: string; dataBase64: string },
		) => Promise<unknown>;
		openAttachment?: (settings: unknown, itemKey: string, attachmentKey: string) => Promise<unknown>;
		revealItem?: (settings: unknown, itemKey: string) => Promise<unknown>;
	}
	const stubs = transport as unknown as LibraryStubs;

	afterEach(() => {
		for (const name of stubbed) delete (stubs as Record<string, unknown>)[name];
	});

	async function waitFor(check: () => boolean): Promise<void> {
		for (let i = 0; i < 200 && !check(); i++) await Bun.sleep(5);
		expect(check()).toBe(true);
	}

	const toastsOf = () =>
		mock.tabMessages.filter((m) => (m.message as { type?: string }).type === "zinc:toast");

	function mockDesktop(addUrl: Record<string, unknown>): void {
		globalThis.fetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url.endsWith("/api/health")) return jsonResp({ error: "not found" }, 404);
			if (url.endsWith("/connector/ping")) return jsonResp({ zinc: true, version: "0.9.0" }, 200);
			if (url.endsWith("/api/add/url")) return jsonResp(addUrl, 201);
			if (url.endsWith("/api/add/identifier")) {
				return jsonResp({ item: { data: { key: "ID1", title: "By DOI" } } }, 201);
			}
			return jsonResp({ error: "not found" }, 404);
		}) as typeof fetch;
	}

	test("fromPopup suppresses every in-page toast; other callers keep them", async () => {
		await saveSettings({ mode: "desktop", desktopPort: 23120, showPageToast: true });
		mockDesktop({ item: { data: { key: "T1", title: "Toast Study" } } });
		mock.tabsById.set(31, { id: 31, url: "https://journal.example/toast", title: "Toast Study" });

		const quiet = await mock.dispatchMessage({
			type: "zinc:saveCurrentTab",
			tabId: 31,
			includePdf: false,
			fromPopup: true,
		});
		expect(quiet.response).toMatchObject({ ok: true, key: "T1" });
		await mock.dispatchMessage({
			type: "zinc:saveIdentifier",
			identifier: "10.1000/toast",
			tabId: 31,
			fromPopup: true,
		});
		expect(toastsOf()).toHaveLength(0);

		await mock.dispatchMessage({
			type: "zinc:saveCurrentTab",
			tabId: 31,
			includePdf: false,
			fromPopup: false,
		});
		expect(toastsOf().length).toBe(2);
		expect((toastsOf()[0]!.message as { status: string }).status).toBe("saving");

		await mock.dispatchMessage({
			type: "zinc:saveIdentifier",
			identifier: "10.1000/toast",
			tabId: 31,
		});
		expect(toastsOf().length).toBe(3);
	});

	test("pageDetected looks the page up and shows a persistent green check plus 'In Zinc' tooltip", async () => {
		const tabUrl = "https://journal.example/known";
		mock.tabsById.set(32, { id: 32, url: tabUrl, title: "Known" });
		const queries: Array<Record<string, string>> = [];
		stubs.lookupExistingItem = async (_s, query) => {
			queries.push(query);
			return {
				key: "K1",
				title: "Known Paper",
				itemType: "journalArticle",
				collections: [],
				pdfAttachment: { key: "A1", title: "PDF", contentType: "application/pdf", hasFile: true },
			};
		};

		const res = await mock.dispatchMessage(
			{
				type: "zinc:pageDetected",
				url: tabUrl,
				itemType: "journalArticle",
				label: "Journal Article",
				doi: "10.1000/known",
				canonicalUrl: "https://journal.example/canonical",
			},
			{ id: EXT_ID, tab: { id: 32, url: tabUrl } },
		);
		expect(res.response).toEqual({ ok: true, iconKey: "article" });

		await waitFor(() =>
			mock.badgeCalls.some((c) => c.fn === "setTitle" && String(c.details.title).startsWith("In Zinc:")),
		);
		expect(queries[0]).toMatchObject({
			url: tabUrl,
			canonicalUrl: "https://journal.example/canonical",
			doi: "10.1000/known",
		});
		expect(
			mock.badgeCalls.some(
				(c) => c.fn === "setBadgeBackgroundColor" && c.details.tabId === 32 && c.details.color === "#1F7A4C",
			),
		).toBe(true);
		expect(
			mock.badgeCalls.some(
				(c) => c.fn === "setBadgeText" && c.details.tabId === 32 && c.details.text === "✓",
			),
		).toBe(true);
		// A page lookup that an earlier test left in flight may still touch other tabs.
		const tab32 = (fn: string) =>
			mock.badgeCalls.filter((c) => c.fn === fn && c.details.tabId === 32);
		expect(tab32("setTitle").at(-1)?.details).toEqual({
			tabId: 32,
			title: "In Zinc: Known Paper (PDF attached)",
		});

		// getState does a live lookup, so a newly removed item clears the badge.
		await saveSettings({ mode: "desktop", desktopPort: 23120 });
		mockDesktop({});
		const state = await mock.dispatchMessage({ type: "zinc:getState", tabId: 32 });
		expect(state.response).toMatchObject({
			ok: true,
			activeTab: { existingItem: { key: "K1", pdfAttachment: { key: "A1" } } },
		});

		stubs.lookupExistingItem = async () => null;
		const gone = await mock.dispatchMessage({ type: "zinc:getState", tabId: 32 });
		expect((gone.response as { activeTab: Record<string, unknown> }).activeTab).not.toHaveProperty(
			"existingItem",
		);
		expect(tab32("setBadgeText").at(-1)?.details).toEqual({
			tabId: 32,
			text: "",
		});
	});

	test("saving a PDF page falls back to the browser session and uploads verified %PDF- bytes", async () => {
		await saveSettings({ mode: "desktop", desktopPort: 23120 });
		mockDesktop({
			item: { data: { key: "P1", title: "Study" } },
			pdfAttached: false,
			pdfError: "PDF download failed: forbidden (HTTP 403)",
		});
		mock.tabsById.set(33, { id: 33, url: PDF_URL, title: "Study PDF" });
		const uploads: Array<{ parentKey: string; filename: string; dataBase64: string }> = [];
		stubs.attachPdfBytes = async (_s, parentKey, pdf) => {
			uploads.push({ parentKey, ...pdf });
			return { ok: true, attachmentKey: "ATT9", mode: "desktop" };
		};

		// The page cannot fetch it (cross-origin viewer); the service worker can.
		const bgFetches: Array<{ url: string; init?: RequestInit }> = [];
		const desktopFetch = globalThis.fetch;
		globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url === PDF_URL) {
				bgFetches.push({ url, init });
				return new Response(PDF_BYTES, { status: 200 });
			}
			return desktopFetch(input, init);
		}) as typeof fetch;
		mock.chrome.tabs.sendMessage = async (tabId, message) => {
			mock.tabMessages.push({ tabId, message });
			const type = (message as { type?: string }).type;
			if (type === "zinc:capturePage") throw new Error("no capture");
			if (type === "zinc:fetchPdfBytes") return { ok: false, error: "blocked by CORS" } as never;
			return { ok: true } as never;
		};

		const saved = await mock.dispatchMessage({
			type: "zinc:saveCurrentTab",
			tabId: 33,
			includePdf: true,
			fromPopup: true,
		});
		expect(saved.response).toMatchObject({
			ok: true,
			key: "P1",
			pdfAttached: true,
			pdfAttachmentKey: "ATT9",
		});
		expect((saved.response as { pdfError?: string }).pdfError).toBeUndefined();
		expect(
			mock.tabMessages.some(
				(m) => (m.message as { type?: string; pdfUrl?: string }).type === "zinc:fetchPdfBytes",
			),
		).toBe(true);
		expect(bgFetches[0]?.init?.headers).toEqual({ Accept: "application/pdf, */*;q=0.5" });
		expect(uploads).toHaveLength(1);
		expect(uploads[0]).toMatchObject({ parentKey: "P1", filename: "study.pdf" });
		expect(atob(uploads[0]!.dataBase64).startsWith("%PDF-")).toBe(true);

		// The tab now carries the in-library check and "PDF attached" tooltip.
		expect(mock.badgeCalls.filter((c) => c.fn === "setTitle").at(-1)?.details).toEqual({
			tabId: 33,
			title: "In Zinc: Study (PDF attached)",
		});
	});

	test("a non-PDF response is never uploaded and keeps the save, surfacing pdfError", async () => {
		await saveSettings({ mode: "desktop", desktopPort: 23120 });
		mockDesktop({
			item: { data: { key: "P2", title: "Login wall" } },
			pdfAttached: false,
		});
		mock.tabsById.set(34, { id: 34, url: PDF_URL, title: "Login wall" });
		let uploaded = false;
		stubs.attachPdfBytes = async () => {
			uploaded = true;
			return { ok: true, attachmentKey: "NO" };
		};
		const desktopFetch = globalThis.fetch;
		globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url === PDF_URL) return new Response("<html>Sign in</html>", { status: 200 });
			return desktopFetch(input, init);
		}) as typeof fetch;

		const res = await mock.dispatchMessage({
			type: "zinc:saveCurrentTab",
			tabId: 34,
			includePdf: true,
			fromPopup: true,
		});
		expect(res.response).toMatchObject({
			ok: true,
			key: "P2",
			pdfError: "The link did not return a PDF file",
		});
		expect((res.response as { pdfAttached?: boolean }).pdfAttached).toBeFalsy();
		expect(uploaded).toBe(false);
	});

	test("zinc:attachPdfToExisting uploads the tab's PDF to the existing item and updates its badge title", async () => {
		await saveSettings({ mode: "desktop", desktopPort: 23120 });
		mock.tabsById.set(35, { id: 35, url: PDF_URL, title: "Existing" });
		const tabUrl = PDF_URL;
		stubs.lookupExistingItem = async () => ({
			key: "E1",
			title: "Existing",
			itemType: "journalArticle",
			collections: [],
		});
		await mock.dispatchMessage(
			{ type: "zinc:pageDetected", url: tabUrl, itemType: "journalArticle", isPdf: true },
			{ id: EXT_ID, tab: { id: 35, url: tabUrl } },
		);
		await waitFor(() =>
			mock.badgeCalls.some((c) => c.fn === "setTitle" && c.details.title === "In Zinc: Existing"),
		);

		let uploadedTo = "";
		stubs.attachPdfBytes = async (_s, parentKey) => {
			uploadedTo = parentKey;
			return { ok: true, attachmentKey: "ATT5", mode: "desktop" };
		};
		const desktopFetch = globalThis.fetch;
		globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url === PDF_URL) return new Response(PDF_BYTES, { status: 200 });
			return desktopFetch(input, init);
		}) as typeof fetch;

		const res = await mock.dispatchMessage({
			type: "zinc:attachPdfToExisting",
			tabId: 35,
			itemKey: "E1",
		});
		expect(res.response).toEqual({ ok: true, pdfAttachmentKey: "ATT5" });
		expect(uploadedTo).toBe("E1");
		expect(mock.badgeCalls.filter((c) => c.fn === "setTitle").at(-1)?.details).toEqual({
			tabId: 35,
			title: "In Zinc: Existing (PDF attached)",
		});
	});

	test("zinc:openPdf opens Zinc's built-in web reader, and zinc:revealItem forwards attachmentKey to Desktop", async () => {
		await saveSettings({ mode: "auto" });
		const opened = await mock.dispatchMessage({ type: "zinc:openPdf", itemKey: "K1", attachmentKey: "A1" });
		expect(opened.response).toEqual({ ok: true });
		expect(mock.createdTabs.at(-1)).toEqual({
			url: `chrome-extension://${EXT_ID}/library/reader/index.html?attachment=A1`,
			active: true,
		});

		await saveSettings({ mode: "browser" });
		const inBrowser = await mock.dispatchMessage({ type: "zinc:openPdf", itemKey: "K1", attachmentKey: "A1" });
		expect(inBrowser.response).toEqual({ ok: true });
		expect(mock.createdTabs.at(-1)).toEqual({
			url: `chrome-extension://${EXT_ID}/library/reader/index.html?attachment=A1&mode=browser`,
			active: true,
		});

		const missingKey = await mock.dispatchMessage({ type: "zinc:openPdf", itemKey: "K1", attachmentKey: "" });
		expect(missingKey.response).toMatchObject({ ok: false });

		const revealCalls: unknown[] = [];
		stubs.revealItem = async (_s, itemKey, attachmentKey) => {
			revealCalls.push({ itemKey, attachmentKey });
			return { ok: true, openLibrary: true };
		};
		const revealed = await mock.dispatchMessage({
			type: "zinc:revealItem",
			itemKey: "K1",
			attachmentKey: "A1",
		});
		expect(revealed.response).toEqual({ ok: true });
		expect(revealCalls).toEqual([{ itemKey: "K1", attachmentKey: "A1" }]);
		expect(mock.createdTabs.at(-1)?.url).toBe(
			`chrome-extension://${EXT_ID}/library/library.html?mode=browser&item=K1`,
		);
	});
});

describe("background.ts — multi-item search-result picker", () => {
	const SEARCH_URL = "https://scholar.google.com/scholar?q=numpy";
	const bag = transport as unknown as Record<string, unknown>;
	const stubbed = ["saveIdentifier", "savePage", "attachPdfBytes", "lookupExistingItem"] as const;

	afterEach(() => {
		for (const name of stubbed) delete bag[name];
	});

	const toastsOf = () =>
		mock.tabMessages.filter((m) => (m.message as { type?: string }).type === "zinc:toast");

	const CANDIDATES = [
		{
			id: "r1",
			title: "One",
			identifier: "PMID:111",
			url: "https://pubmed.ncbi.nlm.nih.gov/111/",
			pdfUrl: "https://pmc.example/one.pdf",
		},
		{
			id: "r2",
			title: "Two",
			url: "https://site.example/two",
			pdfUrl: "https://site.example/two.pdf",
		},
		{
			id: "r3",
			title: "Three",
			identifier: "arXiv:2601.00003",
			pdfUrl: "https://arxiv.org/pdf/2601.00003.pdf",
		},
		{ id: "r4", title: "Four", url: "https://site.example/four" },
		{ id: "r5", title: "Five" },
	];

	test("zinc:getSearchResults injects the content script and relays the extracted rows", async () => {
		mock.tabsById.set(41, { id: 41, url: SEARCH_URL, title: "numpy - Google Scholar" });
		mock.chrome.tabs.sendMessage = async (tabId, message) => {
			mock.tabMessages.push({ tabId, message });
			return {
				ok: true,
				items: [
					{ id: "r1", title: "  One  ", year: "2020", pdfUrl: "https://x.example/1.pdf", junk: 1 },
					{ id: "r2", title: "" },
					"not an object",
				],
			} as never;
		};

		const res = await mock.dispatchMessage({ type: "zinc:getSearchResults", tabId: 41 });
		expect(res.response).toEqual({
			ok: true,
			items: [{ id: "r1", title: "One", year: "2020", pdfUrl: "https://x.example/1.pdf" }],
		});
		expect(mock.tabMessages).toEqual([
			{ tabId: 41, message: { type: "zinc:extractSearchResults" } },
		]);

		mock.tabsById.set(42, { id: 42, url: "chrome://extensions", title: "Extensions" });
		const internal = await mock.dispatchMessage({ type: "zinc:getSearchResults", tabId: 42 });
		expect(internal.response).toMatchObject({ ok: false });

		mock.chrome.tabs.sendMessage = async () => {
			throw new Error("Receiving end does not exist");
		};
		const dead = await mock.dispatchMessage({ type: "zinc:getSearchResults", tabId: 41 });
		expect(dead.response).toEqual({ ok: false, error: "Receiving end does not exist" });
	});

	test("zinc:saveBatchItems saves identifier and URL items in order, attaches PDFs, and stays quiet from the popup", async () => {
		await saveSettings({ showPageToast: true });
		mock.tabsById.set(43, { id: 43, url: SEARCH_URL, title: "numpy - Google Scholar" });

		const calls: string[] = [];
		let inFlight = 0;
		let maxInFlight = 0;
		const tracked = async <T>(label: string, result: T): Promise<T> => {
			inFlight++;
			maxInFlight = Math.max(maxInFlight, inFlight);
			calls.push(label);
			await Promise.resolve();
			inFlight--;
			return result;
		};
		const identifierArgs: Array<{ id: string; options: unknown }> = [];
		const pageArgs: Array<{ page: unknown; options: unknown }> = [];
		bag.saveIdentifier = async (_s: unknown, identifier: string, options: unknown) => {
			identifierArgs.push({ id: identifier, options });
			return tracked(
				identifier,
				identifier === "arXiv:2601.00003"
					? { ok: true, key: "K3", title: "Three", mode: "desktop", duplicate: true }
					: {
						ok: true,
						key: "K1",
						title: "One (PubMed)",
						mode: "desktop",
						itemType: "journalArticle",
					},
			);
		};
		bag.savePage = async (_s: unknown, page: { url: string }, options: unknown) => {
			pageArgs.push({ page, options });
			return tracked(
				page.url,
				page.url.endsWith("/four")
					? { ok: false, mode: "desktop", error: "Desktop refused the page" }
					: { ok: true, key: "K2", title: "Two", mode: "desktop", pdfAttached: true },
			);
		};
		const uploads: Array<{ parentKey: string; filename: string }> = [];
		bag.attachPdfBytes = async (_s: unknown, parentKey: string, pdf: { filename: string }) => {
			uploads.push({ parentKey, filename: pdf.filename });
			return { ok: true, attachmentKey: `ATT-${parentKey}` };
		};
		// The duplicate already owns a PDF, so it must not receive a second attachment.
		bag.lookupExistingItem = async () => ({
			key: "K3",
			title: "Three",
			itemType: "preprint",
			collections: [],
			pdfAttachment: { key: "OLD", title: "PDF", contentType: "application/pdf", hasFile: true },
		});
		mock.chrome.tabs.sendMessage = async (tabId, message) => {
			mock.tabMessages.push({ tabId, message });
			const m = message as { type?: string };
			if (m.type === "zinc:fetchPdfBytes") {
				return { ok: true, dataBase64: "JVBERi0xLjQ=", filename: "one.pdf" } as never;
			}
			return { ok: true } as never;
		};

		const res = await mock.dispatchMessage({
			type: "zinc:saveBatchItems",
			tabId: 43,
			items: CANDIDATES,
			collectionKey: "COL1",
			tags: ["numpy", "python"],
			includePdf: true,
			fromPopup: true,
		});

		expect(res.response).toEqual({
			ok: true,
			saved: 2,
			duplicates: 1,
			failed: 2,
			pdfsAttached: 2,
			results: [
				{ id: "r1", title: "One (PubMed)", ok: true, key: "K1", pdfAttached: true },
				{ id: "r2", title: "Two", ok: true, key: "K2", pdfAttached: true },
				{ id: "r3", title: "Three", ok: true, key: "K3", duplicate: true },
				{ id: "r4", title: "Four", ok: false, error: "Desktop refused the page" },
				{
					id: "r5",
					title: "Five",
					ok: false,
					error: "This result has no identifier or link to save.",
				},
			],
		});

		// Identifier items go through metadata enrichment; URL items through the page path.
		expect(identifierArgs).toEqual([
			{ id: "PMID:111", options: { collectionKey: "COL1", tags: ["numpy", "python"] } },
			{ id: "arXiv:2601.00003", options: { collectionKey: "COL1", tags: ["numpy", "python"] } },
		]);
		expect(pageArgs[0]).toEqual({
			page: {
				url: "https://site.example/two",
				title: "Two",
				isPdf: false,
				pdfUrl: "https://site.example/two.pdf",
			},
			options: { collectionKey: "COL1", tags: ["numpy", "python"], includePdf: true },
		});
		// Sequential, never parallel, and in selection order.
		expect(maxInFlight).toBe(1);
		expect(calls).toEqual([
			"PMID:111",
			"https://site.example/two",
			"arXiv:2601.00003",
			"https://site.example/four",
		]);
		// Only the identifier item without a Desktop-attached PDF is uploaded from the browser.
		expect(uploads).toEqual([{ parentKey: "K1", filename: "one.pdf" }]);

		// Successful and duplicate saves land in recent saves (newest first); failures do not.
		const recent = await loadRecentSaves();
		expect(recent.map((r) => r.key)).toEqual(["K3", "K2", "K1"]);
		expect(recent[2]).toMatchObject({
			title: "One (PubMed)",
			identifier: "PMID:111",
			itemType: "journalArticle",
			collectionKey: "COL1",
		});
		expect(recent[0]!.duplicate).toBe(true);

		// Green check on the search tab, and no in-page toast when the popup shows the result.
		expect(mock.badgeCalls).toContainEqual({
			fn: "setBadgeText",
			details: { tabId: 43, text: "✓" },
		});
		expect(toastsOf()).toHaveLength(0);
	});

	test("zinc:saveBatchItems toasts progress and summary outside the popup, and rejects an empty selection", async () => {
		await saveSettings({ showPageToast: true });
		mock.tabsById.set(44, { id: 44, url: SEARCH_URL, title: "numpy - Google Scholar" });
		bag.saveIdentifier = async (_s: unknown, identifier: string) => ({
			ok: true,
			key: identifier,
			title: identifier,
			mode: "desktop",
		});

		const empty = await mock.dispatchMessage({ type: "zinc:saveBatchItems", tabId: 44, items: [] });
		expect(empty.response).toEqual({ ok: false, error: "Select at least one item to save." });
		expect(toastsOf()).toHaveLength(0);

		const res = await mock.dispatchMessage({
			type: "zinc:saveBatchItems",
			tabId: 44,
			items: [
				{ id: "r1", title: "One", identifier: "PMID:1" },
				{ id: "r2", title: "Two", identifier: "PMID:2" },
			],
			includePdf: false,
		});
		expect(res.response).toMatchObject({ ok: true, saved: 2, duplicates: 0, failed: 0 });
		const toasts = toastsOf().map((m) => m.message as { status: string; title: string });
		expect(toasts.map((t) => t.status)).toEqual(["saving", "success"]);
		expect(toasts[0]!.title).toBe("Saving 2 items to Zinc…");
		expect(toasts[1]!.title).toBe("Saved 2 items to Zinc");
	});
});

describe("background.ts — favIconUrl sanitization and forwarding", () => {
	test("sanitizeFavIconUrl preserves valid remote http(s) and PNG data URIs and rejects unsafe or oversized inputs", () => {
		// Valid remote URLs
		expect(sanitizeFavIconUrl("https://onlinelibrary.wiley.com/favicon.ico")).toBe(
			"https://onlinelibrary.wiley.com/favicon.ico",
		);
		expect(sanitizeFavIconUrl("  http://example.org/assets/icon.png  ")).toBe(
			"http://example.org/assets/icon.png",
		);

		// Valid PNG data URI
		const validPng = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
		expect(sanitizeFavIconUrl(validPng)).toBe(validPng);

		// Boundary lengths: exact max allowed
		const exactMaxUrl = `https://example.org/${"a".repeat(2048 - "https://example.org/".length)}`;
		expect(exactMaxUrl.length).toBe(2048);
		expect(sanitizeFavIconUrl(exactMaxUrl)).toBe(exactMaxUrl);
		expect(sanitizeFavIconUrl(`${exactMaxUrl}a`)).toBeUndefined();

		const exactMaxDataUri = `data:image/png;base64,${"A".repeat(96 * 1024 - "data:image/png;base64,".length)}`;
		expect(exactMaxDataUri.length).toBe(96 * 1024);
		expect(sanitizeFavIconUrl(exactMaxDataUri)).toBe(exactMaxDataUri);
		expect(sanitizeFavIconUrl(`${exactMaxDataUri}A`)).toBeUndefined();

		// Empty / missing
		expect(sanitizeFavIconUrl(undefined)).toBeUndefined();
		expect(sanitizeFavIconUrl("")).toBeUndefined();
		expect(sanitizeFavIconUrl("   ")).toBeUndefined();

		// Unsafe / internal / local schemes and hosts
		expect(sanitizeFavIconUrl("chrome://favicon/https://example.org")).toBeUndefined();
		expect(sanitizeFavIconUrl("edge://favicon/https://example.org")).toBeUndefined();
		expect(sanitizeFavIconUrl("moz-extension://abc123/icon.png")).toBeUndefined();
		expect(sanitizeFavIconUrl("about:blank")).toBeUndefined();
		expect(sanitizeFavIconUrl("javascript:alert(1)")).toBeUndefined();
		expect(sanitizeFavIconUrl("file:///etc/passwd")).toBeUndefined();
		expect(sanitizeFavIconUrl("http://localhost:3000/favicon.ico")).toBeUndefined();
		expect(sanitizeFavIconUrl("https://sub.localhost/favicon.ico")).toBeUndefined();
		expect(sanitizeFavIconUrl("http://127.0.0.1:8080/favicon.ico")).toBeUndefined();
		expect(sanitizeFavIconUrl("http://[::1]:3000/favicon.ico")).toBeUndefined();

		// Non-PNG or empty data URIs
		expect(sanitizeFavIconUrl("data:image/png;base64,")).toBeUndefined();
		expect(sanitizeFavIconUrl("data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=")).toBeUndefined();
		expect(sanitizeFavIconUrl("data:image/jpeg;base64,/9j/4AAQSkZJRg==")).toBeUndefined();
		expect(sanitizeFavIconUrl("data:text/html;base64,PGh0bWw+")).toBeUndefined();
	});

	test("handleSaveCurrentTab forwards sanitized tab.favIconUrl across content-script and PDF fallback captures and strips unsafe schemes", async () => {
		await saveSettings({ mode: "desktop", desktopPort: 23120 });

		const savedBodies: Array<Record<string, unknown>> = [];
		globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url.endsWith("/api/health")) return jsonResp({ error: "not found" }, 404);
			if (url.endsWith("/connector/ping")) return jsonResp({ zinc: true, version: "0.9.0" }, 200);
			if (url.endsWith("/api/add/url")) {
				savedBodies.push(JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>);
				return jsonResp({ item: { data: { key: `FAV${savedBodies.length}`, title: "Saved" } } }, 201);
			}
			return jsonResp({ error: "not found" }, 404);
		}) as typeof fetch;

		// 1. Content-script capture path forwards valid https favIconUrl
		mock.tabsById.set(61, {
			id: 61,
			url: "https://onlinelibrary.wiley.com/doi/10.1000/xyz",
			title: "Wiley Article",
			favIconUrl: "https://onlinelibrary.wiley.com/favicon.ico",
		});
		mock.scriptInjectSucceeds = true;
		mock.captureResponse = {
			ok: true,
			page: {
				url: "https://onlinelibrary.wiley.com/doi/10.1000/xyz",
				title: "Wiley Article",
				html: "<html><head><title>Wiley Article</title></head></html>",
				isPdf: false,
			},
		};
		const res1 = await mock.dispatchMessage({
			type: "zinc:saveCurrentTab",
			tabId: 61,
			includePdf: false,
			fromPopup: true,
		});
		expect(res1.response).toMatchObject({ ok: true, key: "FAV1" });
		expect(savedBodies[0]?.favIconUrl).toBe("https://onlinelibrary.wiley.com/favicon.ico");

		// 2. Fallback / PDF tab capture path forwards valid PNG data URI favIconUrl
		const pngIcon = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
		mock.tabsById.set(62, {
			id: 62,
			url: "https://journal.example/paper.pdf",
			title: "Paper PDF",
			favIconUrl: pngIcon,
		});
		mock.scriptInjectSucceeds = false;
		mock.captureResponse = undefined;
		const res2 = await mock.dispatchMessage({
			type: "zinc:saveCurrentTab",
			tabId: 62,
			includePdf: false,
			fromPopup: true,
		});
		expect(res2.response).toMatchObject({ ok: true, key: "FAV2" });
		expect(savedBodies[1]?.favIconUrl).toBe(pngIcon);

		// 3. Unsafe scheme (chrome://favicon/...) is stripped and omitted
		mock.tabsById.set(63, {
			id: 63,
			url: "https://journal.example/other",
			title: "Other Article",
			favIconUrl: "chrome://favicon/https://journal.example/other",
		});
		const res3 = await mock.dispatchMessage({
			type: "zinc:saveCurrentTab",
			tabId: 63,
			includePdf: false,
			fromPopup: true,
		});
		expect(res3.response).toMatchObject({ ok: true, key: "FAV3" });
		expect(savedBodies[2]).not.toHaveProperty("favIconUrl");
	});
});
