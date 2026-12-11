// SPDX-License-Identifier: Apache-2.0

import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { loadSettings, saveSettings } from "../src/background.ts";
import {
	DEFAULT_SETTINGS as OPTIONS_DEFAULT_SETTINGS,
	formatTranslatorStatus,
	validateSettings,
} from "../src/options/options.ts";
import {
	TRANSLATOR_INDEX_TTL_MS,
	TranslatorManager,
	computeTranslatorStatus,
	createEmptyTranslatorCache,
	findCandidateTreeFilesForUrl,
	formatByteSize,
	getTranslatorJsRunner,
	isTranslatorIndexFresh,
	matchTranslatorsForUrl,
	parseTranslatorHeader,
	sanitizeTranslatorCache,
	setTranslatorJsRunner,
	type TranslatorHeader,
	type TranslatorStorageLike,
	type TranslatorTreeEntry,
} from "../src/translators.ts";
import {
	DEFAULT_SETTINGS,
	STORAGE_KEY_TRANSLATOR_CACHE,
	type ChromeApi,
} from "../src/types.ts";

const EXT_ROOT = resolve(import.meta.dir, "..");

function createMemoryStorage(): {
	storage: TranslatorStorageLike;
	data: Record<string, unknown>;
} {
	const data: Record<string, unknown> = {};
	const storage: TranslatorStorageLike = {
		async get(keys) {
			if (typeof keys === "string") return { [keys]: data[keys] };
			if (Array.isArray(keys)) {
				const out: Record<string, unknown> = {};
				for (const k of keys) out[k] = data[k];
				return out;
			}
			return { ...data };
		},
		async set(items) {
			Object.assign(data, items);
		},
		async remove(keys) {
			const list = Array.isArray(keys) ? keys : [keys];
			for (const k of list) delete data[k];
		},
	};
	return { storage, data };
}

function makeTranslatorSource(header: Record<string, unknown>, body = ""): string {
	return `${JSON.stringify(header, null, "\t")}\n\n${body || 'function detectWeb() { return "webpage"; }\n'}`;
}

const FIXTURE_TRANSLATORS: Record<string, { sha: string; source: string }> = {
	"BBC News.js": {
		sha: "sha-bbc-v1",
		source: makeTranslatorSource(
			{
				translatorID: "bbc-news-001",
				label: "BBC News",
				creator: "Test",
				target: "^https?://(?:www\\.)?bbc\\.(?:co\\.uk|com)/news/",
				minVersion: "3.0",
				maxVersion: "",
				priority: 100,
				inRepository: true,
				translatorType: 4,
				browserSupport: "gcsibv",
				lastUpdated: "2026-03-01 12:00:00",
			},
			'function detectWeb(doc, url) { return "newspaperArticle"; }',
		),
	},
	"Amazon.com.js": {
		sha: "sha-amazon-v1",
		source: makeTranslatorSource(
			{
				translatorID: "amazon-001",
				label: "Amazon.com",
				target: "^https?://(?:www\\.)?amazon\\.(?:com|co\\.uk)/(?:dp|gp/product)/",
				priority: 100,
				translatorType: 4,
				lastUpdated: "2026-04-02 08:30:00",
			},
			'function detectWeb(doc, url) { return "book"; }',
		),
	},
	"The Lancet.js": {
		sha: "sha-lancet-v1",
		source: makeTranslatorSource(
			{
				translatorID: "lancet-001",
				label: "The Lancet",
				target: "^https?://(?:www\\.)?thelancet\\.com/journals/",
				priority: 80,
				translatorType: 4,
				lastUpdated: "2026-05-10 10:00:00",
			},
			'function detectWeb(doc, url) { return "journalArticle"; }',
		),
	},
	"Wikipedia.js": {
		sha: "sha-wiki-v1",
		source: makeTranslatorSource(
			{
				translatorID: "wiki-001",
				label: "Wikipedia",
				target: "^https?://[a-z-]+\\.wikipedia\\.org/wiki/",
				priority: 100,
				translatorType: 4,
				lastUpdated: "2026-02-15 09:00:00",
			},
			'function detectWeb(doc, url) { return "encyclopediaArticle"; }',
		),
	},
};

function createMockGitHubFetch(
	files: Record<string, { sha: string; source: string }> = FIXTURE_TRANSLATORS,
	commitSha = "deadbeef1234567890",
): { fetchFn: typeof fetch; calls: string[] } {
	const calls: string[] = [];
	const fetchFn = (async (input: string | URL | Request) => {
		const url = typeof input === "string" ? input : input.toString();
		calls.push(url);

		if (url.startsWith("https://api.github.com/repos/zotero/translators/git/trees/")) {
			return new Response(
				JSON.stringify({
					sha: commitSha,
					tree: [
						...Object.entries(files).map(([path, info]) => ({
							path,
							type: "blob",
							sha: info.sha,
							size: info.source.length,
						})),
						// Non-JS & nested files must be ignored by the tree parser
						{ path: "README.md", type: "blob", sha: "readme-sha", size: 120 },
						{ path: "tests/foo.js", type: "blob", sha: "nested-sha", size: 42 },
					],
				}),
				{ status: 200, headers: { "Content-Type": "application/json" } },
			);
		}

		const rawPrefix = "https://raw.githubusercontent.com/zotero/translators/";
		if (url.startsWith(rawPrefix)) {
			const rest = url.slice(rawPrefix.length);
			const slash = rest.indexOf("/");
			const encodedPath = slash >= 0 ? rest.slice(slash + 1) : "";
			const decodedPath = decodeURIComponent(encodedPath);
			const entry = files[decodedPath];
			if (entry) {
				return new Response(entry.source, {
					status: 200,
					headers: { "Content-Type": "text/plain; charset=utf-8" },
				});
			}
		}

		return new Response("Not Found", { status: 404 });
	}) as typeof fetch;

	return { fetchFn, calls };
}

const originalChrome = globalThis.chrome;

afterEach(() => {
	setTranslatorJsRunner(null);
	globalThis.chrome = originalChrome;
});

describe("parseTranslatorHeader — leading JSON block parsing without eval()", () => {
	test("parses standard Zotero header with BOM, comments, escaped quotes, and nested braces", () => {
		const src = `\uFEFF// Leading comment\n/* Block comment */\n{\n\t"translatorID": "abc-123",\n\t"label": "Journal \\"Quoted\\" {Test}",\n\t"target": "^https?://example\\\\.org/article/",\n\t"priority": 120,\n\t"translatorType": 4,\n\t"lastUpdated": "2026-06-01 00:00:00",\n\t"configOptions": { "async": true }\n}\nfunction detectWeb() { const x = { a: 1 }; return x; }`;

		const header = parseTranslatorHeader(src);
		expect(header).toEqual({
			translatorID: "abc-123",
			label: 'Journal "Quoted" {Test}',
			target: "^https?://example\\.org/article/",
			priority: 120,
			translatorType: 4,
			lastUpdated: "2026-06-01 00:00:00",
		});
	});

	test("defaults priority to 100 when omitted and allows null target", () => {
		const src = `{"translatorID":"id-1","label":"Export Only","target":null,"translatorType":2}\nfunction doExport(){}`;
		expect(parseTranslatorHeader(src)).toEqual({
			translatorID: "id-1",
			label: "Export Only",
			target: null,
			priority: 100,
			translatorType: 2,
		});
	});

	test("rejects malformed, unterminated, non-JSON, or incomplete headers", () => {
		expect(parseTranslatorHeader("")).toBeNull();
		expect(parseTranslatorHeader("function detectWeb() {}")).toBeNull();
		expect(parseTranslatorHeader("{ unquotedKey: 1 }")).toBeNull();
		expect(parseTranslatorHeader('{"translatorID": "unterminated"')).toBeNull();
		expect(parseTranslatorHeader("[]")).toBeNull();
		expect(parseTranslatorHeader('{"label":"No ID","translatorType":4}')).toBeNull();
		expect(parseTranslatorHeader('{"translatorID":"id","translatorType":4}')).toBeNull();
		expect(parseTranslatorHeader('{"translatorID":"id","label":"Bad Type","translatorType":"web"}')).toBeNull();
		expect(parseTranslatorHeader('{"translatorID":"id","label":"Bad Prio","translatorType":4,"priority":"high"}')).toBeNull();
		expect(parseTranslatorHeader('{"translatorID":"id","label":"Bad Target","translatorType":4,"target":123}')).toBeNull();
		expect(parseTranslatorHeader("/* unterminated comment")).toBeNull();
	});
});

describe("matchTranslatorsForUrl & findCandidateTreeFilesForUrl", () => {
	const headers: TranslatorHeader[] = [
		{
			translatorID: "generic-1",
			label: "Embedded Metadata",
			target: "^https?://",
			priority: 300,
			translatorType: 4,
		},
		{
			translatorID: "bbc-1",
			label: "BBC News",
			target: "^https?://(?:www\\.)?bbc\\.(?:co\\.uk|com)/news/",
			priority: 100,
			translatorType: 4,
		},
		{
			translatorID: "amazon-1",
			label: "Amazon.com",
			target: "^https?://(?:www\\.)?amazon\\.(?:com|co\\.uk)/(?:dp|gp/product)/",
			priority: 100,
			translatorType: 4,
		},
		{
			translatorID: "lancet-1",
			label: "The Lancet",
			target: "^https?://(?:www\\.)?thelancet\\.com/journals/",
			priority: 80,
			translatorType: 4,
		},
		{
			translatorID: "wiki-1",
			label: "Wikipedia",
			target: "^https?://[a-z-]+\\.wikipedia\\.org/wiki/",
			priority: 100,
			translatorType: 4,
		},
		{
			translatorID: "bad-regex",
			label: "Broken Regex Translator",
			target: "^https://example.org/[unclosed(",
			priority: 10,
			translatorType: 4,
		},
		{
			translatorID: "export-only",
			label: "BibTeX Export",
			target: "^https?://",
			priority: 1,
			translatorType: 2, // export only, NOT web (4)
		},
	];

	test("matches BBC, Amazon, The Lancet, and Wikipedia sorted by priority while ignoring invalid regexes & non-web translators", () => {
		const bbcMatches = matchTranslatorsForUrl(
			"https://www.bbc.co.uk/news/science-environment-12345",
			headers,
		);
		expect(bbcMatches.map((h) => h.label)).toEqual(["BBC News", "Embedded Metadata"]);

		const amazonMatches = matchTranslatorsForUrl(
			"https://www.amazon.com/dp/0140449132",
			headers,
		);
		expect(amazonMatches.map((h) => h.label)).toEqual(["Amazon.com", "Embedded Metadata"]);

		const lancetMatches = matchTranslatorsForUrl(
			"https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(24)00001-1/fulltext",
			headers,
		);
		expect(lancetMatches.map((h) => h.label)).toEqual(["The Lancet", "Embedded Metadata"]);

		const wikiMatches = matchTranslatorsForUrl(
			"https://en.wikipedia.org/wiki/Reference_management_software",
			headers,
		);
		expect(wikiMatches.map((h) => h.label)).toEqual(["Wikipedia", "Embedded Metadata"]);

		// Export-only translator is excluded by default (webOnly=true), included if webOnly=false
		expect(
			matchTranslatorsForUrl("https://en.wikipedia.org/wiki/Test", headers, { webOnly: false })[0]!
				.label,
		).toBe("BibTeX Export");
	});

	test("selects candidate .js filenames from lightweight file tree for BBC, Amazon, Lancet, and Wikipedia", () => {
		const tree: TranslatorTreeEntry[] = [
			{ path: "BBC News.js", sha: "1" },
			{ path: "Amazon.com.js", sha: "2" },
			{ path: "The Lancet.js", sha: "3" },
			{ path: "Wikipedia.js", sha: "4" },
			{ path: "Nature.js", sha: "5" },
		];

		expect(
			findCandidateTreeFilesForUrl("https://www.bbc.co.uk/news/world-123", tree)[0]?.path,
		).toBe("BBC News.js");
		expect(
			findCandidateTreeFilesForUrl("https://www.amazon.com/dp/B001", tree)[0]?.path,
		).toBe("Amazon.com.js");
		expect(
			findCandidateTreeFilesForUrl("https://www.thelancet.com/journals/lancet/1", tree)[0]?.path,
		).toBe("The Lancet.js");
		expect(
			findCandidateTreeFilesForUrl("https://en.wikipedia.org/wiki/Zinc", tree)[0]?.path,
		).toBe("Wikipedia.js");
	});
});

describe("TranslatorManager — on-demand download, opt-in guard, 7-day TTL, cache clearing, and JS runner hook", () => {
	test("NEVER makes any network request when allowDownload is false", async () => {
		const { storage, data } = createMemoryStorage();
		const { fetchFn, calls } = createMockGitHubFetch();
		const manager = new TranslatorManager({ fetch: fetchFn, storage });

		const result = await manager.resolveForUrl("https://www.bbc.co.uk/news/123", {
			allowDownload: false,
		});
		expect(result).toBeNull();
		expect(calls).toHaveLength(0);
		expect(data[STORAGE_KEY_TRANSLATOR_CACHE]).toBeUndefined();
	});

	test("downloads only the single matching .js translator on demand and reuses cache with 0 extra fetches", async () => {
		const { storage, data } = createMemoryStorage();
		const { fetchFn, calls } = createMockGitHubFetch();
		let clock = Date.parse("2026-12-01T12:00:00Z");
		const manager = new TranslatorManager({
			fetch: fetchFn,
			storage,
			now: () => clock,
		});

		const lancet = await manager.resolveForUrl(
			"https://www.thelancet.com/journals/lancet/article/123",
			{ allowDownload: true },
		);
		expect(lancet?.header.label).toBe("The Lancet");
		expect(lancet?.header.translatorID).toBe("lancet-001");
		expect(lancet?.source).toContain("journalArticle");

		// Only 2 HTTP calls total: 1 lightweight tree JSON + 1 single matching translator file!
		expect(calls).toHaveLength(2);
		expect(calls[0]).toContain("api.github.com/repos/zotero/translators/git/trees/master");
		expect(calls[1]).toContain("The%20Lancet.js");
		expect(calls.some((u) => u.includes("Amazon"))).toBe(false);
		expect(calls.some((u) => u.includes("Wikipedia"))).toBe(false);
		expect(data[STORAGE_KEY_TRANSLATOR_CACHE]).toBeTruthy();

		const status = await manager.getStatus();
		expect(status.installed).toBe(true);
		expect(status.availableCount).toBe(4);
		expect(status.cachedCount).toBe(1);
		expect(status.commitSha).toBe("deadbeef1234567890");
		expect(status.cacheBytes).toBeGreaterThan(0);
		expect(status.stale).toBe(false);

		// Second lookup 1 day later hits local cache with ZERO additional network calls
		clock += 24 * 60 * 60 * 1000;
		const cachedAgain = await manager.resolveForUrl(
			"https://www.thelancet.com/journals/lancet/article/999",
			{ allowDownload: true },
		);
		expect(cachedAgain?.header.translatorID).toBe("lancet-001");
		expect(calls).toHaveLength(2);
	});

	test("enforces 7-day index TTL and refreshes index after expiration", async () => {
		const { storage } = createMemoryStorage();
		const { fetchFn, calls } = createMockGitHubFetch();
		let clock = Date.parse("2026-12-01T00:00:00Z");
		const manager = new TranslatorManager({
			fetch: fetchFn,
			storage,
			now: () => clock,
		});

		const firstCache = await manager.refreshIndex();
		expect(calls).toHaveLength(1);
		expect(isTranslatorIndexFresh(firstCache, clock)).toBe(true);

		// 6 days later -> still fresh, no network request
		clock += 6 * 24 * 60 * 60 * 1000;
		await manager.refreshIndex();
		expect(calls).toHaveLength(1);
		expect((await manager.getStatus()).stale).toBe(false);

		// 7 days + 1ms later -> stale, refreshes tree index
		clock = Date.parse("2026-12-01T00:00:00Z") + TRANSLATOR_INDEX_TTL_MS + 1;
		expect((await manager.getStatus()).stale).toBe(true);
		await manager.refreshIndex();
		expect(calls).toHaveLength(2);
		expect((await manager.getStatus()).stale).toBe(false);
	});

	test("clears cache completely and supports explicit full sync (downloadAll)", async () => {
		const { storage, data } = createMemoryStorage();
		const { fetchFn, calls } = createMockGitHubFetch();
		const manager = new TranslatorManager({ fetch: fetchFn, storage });

		// Lightweight sync refreshes index only (0 .js files downloaded when cache is empty)
		const lightStatus = await manager.syncCatalog({ force: true, downloadAll: false });
		expect(lightStatus.installed).toBe(true);
		expect(lightStatus.availableCount).toBe(4);
		expect(lightStatus.cachedCount).toBe(0);
		expect(calls).toHaveLength(1);

		// Explicit full sync downloads all 4 translators
		const fullStatus = await manager.syncCatalog({ force: true, downloadAll: true });
		expect(fullStatus.cachedCount).toBe(4);
		expect(fullStatus.indexedCount).toBe(4);

		// Clear cache removes storage key and resets status
		const cleared = await manager.clearCache();
		expect(cleared.installed).toBe(false);
		expect(cleared.availableCount).toBe(0);
		expect(cleared.cachedCount).toBe(0);
		expect(cleared.cacheBytes).toBe(0);
		expect(data[STORAGE_KEY_TRANSLATOR_CACHE]).toBeUndefined();
	});

	test("supports injectable QuickJS-WASM runTranslatorJs hook (instance and global)", async () => {
		const { storage } = createMemoryStorage();
		const { fetchFn } = createMockGitHubFetch();
		const manager = new TranslatorManager({ fetch: fetchFn, storage });

		const wiki = await manager.resolveForUrl("https://en.wikipedia.org/wiki/Zotero", {
			allowDownload: true,
		});
		expect(wiki).not.toBeNull();

		// No override registered -> falls back to default lazy QuickJS-WASM runner
		expect(getTranslatorJsRunner()).toBeNull();
		expect(
			await manager.executeIfAvailable({
				url: "https://en.wikipedia.org/wiki/Zotero",
				title: "Zotero",
				translator: wiki!,
			}),
		).toEqual({
			ok: true,
			items: [],
			detectedType: "encyclopediaArticle",
			translatorId: "wiki-001",
			translatorLabel: "Wikipedia",
		});

		// Global QuickJS-WASM runner hook
		setTranslatorJsRunner(async ({ translator }) => ({
			ok: true,
			items: [{ itemType: "encyclopediaArticle", title: translator.header.label }],
		}));
		const globalRes = await manager.executeIfAvailable({
			url: "https://en.wikipedia.org/wiki/Zotero",
			title: "Zotero",
			translator: wiki!,
		});
		expect(globalRes).toEqual({
			ok: true,
			items: [{ itemType: "encyclopediaArticle", title: "Wikipedia" }],
		});

		// Per-instance injected runner overrides global runner
		const customManager = new TranslatorManager({
			fetch: fetchFn,
			storage,
			runTranslatorJs: async () => ({ ok: true, items: [{ itemType: "custom" }] }),
		});
		const localRes = await customManager.executeIfAvailable({
			url: "https://en.wikipedia.org/wiki/Zotero",
			title: "Zotero",
			translator: wiki!,
		});
		expect(localRes).toEqual({ ok: true, items: [{ itemType: "custom" }] });
	});

	test("sanitizes corrupt cache payloads and formats byte sizes cleanly", () => {
		expect(sanitizeTranslatorCache(null)).toEqual(createEmptyTranslatorCache());
		expect(sanitizeTranslatorCache({ treeFiles: ["bad", { path: "A.js", sha: "1" }] }).treeFiles).toEqual([
			{ path: "A.js", sha: "1" },
		]);
		expect(computeTranslatorStatus(createEmptyTranslatorCache()).installed).toBe(false);
		expect(formatByteSize(0)).toBe("0 B");
		expect(formatByteSize(512)).toBe("512 B");
		expect(formatByteSize(2048)).toBe("2.0 KB");
		expect(formatByteSize(2 * 1024 * 1024)).toBe("2.00 MB");
	});
});

describe("Options settings persistence & UI for autoDownloadTranslators", () => {
	test("defaults autoDownloadTranslators to false and persists opt-in toggles cleanly", async () => {
		expect(DEFAULT_SETTINGS.autoDownloadTranslators).toBe(false);
		expect(OPTIONS_DEFAULT_SETTINGS.autoDownloadTranslators).toBe(false);

		const validatedOff = validateSettings({});
		expect(validatedOff).toEqual({ ok: true, settings: OPTIONS_DEFAULT_SETTINGS });

		const validatedOn = validateSettings({ autoDownloadTranslators: true });
		expect(validatedOn.ok).toBe(true);
		if (validatedOn.ok) {
			expect(validatedOn.settings.autoDownloadTranslators).toBe(true);
		}

		// Background storage round-trip
		const { storage } = createMemoryStorage();
		globalThis.chrome = { storage: { local: storage } } as unknown as ChromeApi;

		expect((await loadSettings()).autoDownloadTranslators).toBe(false);
		await saveSettings({ autoDownloadTranslators: true });
		expect((await loadSettings()).autoDownloadTranslators).toBe(true);
		await saveSettings({ autoDownloadTranslators: false });
		expect((await loadSettings()).autoDownloadTranslators).toBe(false);
	});

	test("options.html exposes Optional Zotero Site Translators card and GitHub link with strict MV3 CSP", () => {
		const html = readFileSync(resolve(EXT_ROOT, "src/options/options.html"), "utf8");
		expect(html).toContain("Optional Zotero Site Translators (AGPL-3.0)");
		expect(html).toContain("Automatically download Zotero translators on demand (AGPL-3.0, opt-in)");
		expect(html).toContain('id="auto-download-translators-toggle"');
		expect(html).toContain('id="sync-translators-btn"');
		expect(html).toContain('id="clear-translators-btn"');
		expect(html).toContain('href="https://github.com/zotero/translators"');
		// Toggle must NOT be checked by default
		expect(html).not.toMatch(/id="auto-download-translators-toggle"[^>]*checked/i);
		// Zero inline event handlers
		expect(html).not.toMatch(/\son[a-z]+\s*=/i);

		expect(formatTranslatorStatus(undefined)).toEqual({
			summary: "Not installed",
			meta: "0 cached · 0 B",
		});
	});
});
