// SPDX-License-Identifier: Apache-2.0

import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import {
	TranslatorManager,
	setTranslatorJsRunner,
	stripTranslatorHeader,
	type CachedTranslatorEntry,
	type TranslatorStorageLike,
} from "../src/translators.ts";
import {
	createQuickJsTranslatorRunner,
	isQuickJsLoaded,
	runTranslatorInQuickJs,
} from "../src/translators_wasm.ts";

const EXT_ROOT = resolve(import.meta.dir, "..");

function makeCachedTranslator(
	header: {
		translatorID: string;
		label: string;
		target?: string;
		priority?: number;
		translatorType?: number;
	},
	body: string,
	prefix = "",
): CachedTranslatorEntry {
	const fullHeader = {
		translatorID: header.translatorID,
		label: header.label,
		target: header.target ?? "^https?://example\\.org/",
		priority: header.priority ?? 100,
		translatorType: header.translatorType ?? 4,
	};
	const source = `${prefix}${JSON.stringify(fullHeader, null, "\t")}\n\n${body}`;
	return {
		path: `${header.label}.js`,
		sha: "test-sha-1",
		header: fullHeader,
		source,
		cachedAt: Date.now(),
		byteLength: new TextEncoder().encode(source).byteLength,
	};
}

function createMemoryStorage(): TranslatorStorageLike {
	const data: Record<string, unknown> = {};
	return {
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
}

afterEach(() => {
	setTranslatorJsRunner(null);
});

describe("translators_wasm.ts — lazy-loaded QuickJS-WASM sandbox", () => {
	test("strictly lazy-loads QuickJS-WASM (never instantiated at module import time)", () => {
		// Verify in a pristine Bun process that importing translators_wasm.ts, translators.ts,
		// and background.ts never fetches, compiles, or instantiates QuickJS-WASM until the
		// first actual runTranslatorInQuickJs() call.
		const probe = Bun.spawnSync(
			[
				process.execPath,
				"-e",
				`
				import { isQuickJsLoaded, runTranslatorInQuickJs } from ${JSON.stringify(resolve(EXT_ROOT, "src/translators_wasm.ts"))};
				import ${JSON.stringify(resolve(EXT_ROOT, "src/translators.ts"))};
				import ${JSON.stringify(resolve(EXT_ROOT, "src/background.ts"))};
				const loadedAtImport = isQuickJsLoaded();
				const res = await runTranslatorInQuickJs({
					url: "https://example.org/test",
					title: "Test",
					html: "<html><head><title>Lazy OK</title></head></html>",
					translator: {
						path: "Test.js",
						sha: "1",
						header: { translatorID: "t1", label: "Test", priority: 100, translatorType: 4 },
						source: '{"translatorID":"t1","label":"Test","priority":100,"translatorType":4}\\nfunction detectWeb(){return "webpage";}\\nfunction doWeb(d){var i=new Zotero.Item("webpage");i.title=d.title;i.complete();}',
						cachedAt: 0,
						byteLength: 100
					}
				});
				console.log(JSON.stringify({ loadedAtImport, loadedAfterRun: isQuickJsLoaded(), ok: res.ok, title: res.items?.[0]?.title }));
				`,
			],
			{ stdout: "pipe", stderr: "pipe" },
		);
		expect(probe.exitCode).toBe(0);
		const parsed = JSON.parse(probe.stdout.toString().trim()) as {
			loadedAtImport: boolean;
			loadedAfterRun: boolean;
			ok: boolean;
			title: string;
		};
		expect(parsed.loadedAtImport).toBe(false);
		expect(parsed.loadedAfterRun).toBe(true);
		expect(parsed.ok).toBe(true);
		expect(parsed.title).toBe("Lazy OK");
	});

	test("stripTranslatorHeader removes leading JSON header block including BOM and comments", () => {
		const src = `\uFEFF// comment\n/* block */\n{\n  "translatorID": "id-1",\n  "label": "Test"\n}\nfunction detectWeb() { return "book"; }`;
		expect(stripTranslatorHeader(src).trim()).toBe('function detectWeb() { return "book"; }');
		expect(stripTranslatorHeader("function detectWeb() {}")).toBe("function detectWeb() {}");
	});

	test("executes realistic synthetic Zotero book translator inside QuickJS-WASM with DOM, ZU, and XPath", async () => {
		const html = `<!DOCTYPE html>
<html lang="en">
<head>
	<meta charset="utf-8" />
	<title>Designing Data-Intensive Applications — Catalog</title>
	<meta name="citation_isbn" content="978-1-4493-7332-0" />
	<meta name="citation_doi" content="10.1000/ddia.2017" />
	<meta property="og:title" content="  Designing Data-Intensive Applications &amp; Systems  " />
	<link rel="canonical" href="/books/ddia" />
</head>
<body>
	<h1 id="book-title">Designing Data-Intensive Applications</h1>
	<div class="byline">
		<span class="author-name">Martin Kleppmann</span>
		<span class="author-name">Lovelace, Ada</span>
	</div>
	<div id="pub-meta">
		<span class="publisher">O&#39;Reilly Media</span>
		<time class="pub-date">March 16, 2017</time>
	</div>
	<p class="summary">  Reliable,   scalable, and maintainable systems.  </p>
	<div id="book-tags">
		<a class="tag-chip primary" href="/tags/distributed">Distributed Systems</a>
		<a class="tag-chip" href="/tags/databases">Databases</a>
	</div>
</body>
</html>`;

		const translator = makeCachedTranslator(
			{
				translatorID: "synthetic-book-001",
				label: "Synthetic Book Catalog",
				target: "^https?://books\\.example\\.org/books/",
			},
			`
function detectWeb(doc, url) {
	if (doc.querySelector('meta[name="citation_isbn"]')) {
		return "book";
	}
	return false;
}

function doWeb(doc, url) {
	Zotero.debug("Scraping book from " + doc.location.href);
	var item = new Zotero.Item("book");
	item.url = doc.URL;
	item.title = ZU.superCleanString(ZU.xpathText(doc, "//meta[@property='og:title']/@content"));
	item.ISBN = ZU.cleanISBN(ZU.xpathText(doc, "//meta[@name='citation_isbn']/@content"));
	item.DOI = ZU.xpathText(doc, "//meta[@name='citation_doi']/@content");

	var authorNodes = doc.querySelectorAll(".byline .author-name");
	for (var i = 0; i < authorNodes.length; i++) {
		var raw = ZU.trimInternal(authorNodes[i].textContent);
		var useComma = raw.indexOf(",") !== -1;
		item.creators.push(ZU.cleanAuthor(raw, "author", useComma));
	}

	var pubEl = doc.getElementById("pub-meta");
	var publisherEl = pubEl ? pubEl.getElementsByClassName("publisher")[0] : null;
	if (publisherEl) {
		item.publisher = ZU.unescapeHTML(ZU.trim(publisherEl.innerText));
	}

	var dateEl = doc.querySelector("#pub-meta time.pub-date");
	if (dateEl) {
		item.date = ZU.strToISO(dateEl.textContent);
	}

	var summaryEl = doc.getElementsByTagName("p")[0];
	if (summaryEl) {
		item.abstractNote = ZU.trimInternal(summaryEl.textContent);
	}

	var tagNodes = ZU.xpath(doc, "//*[@id='book-tags']//a[contains(@class, 'tag-chip')]");
	for (var j = 0; j < tagNodes.length; j++) {
		item.tags.push(ZU.trimInternal(tagNodes[j].textContent));
	}

	var canon = doc.querySelector('link[rel="canonical"]');
	if (canon) {
		item.extra = "canonical:" + canon.href;
	}

	item.complete();
}
`,
			"\uFEFF// Leading comment\n",
		);

		const res = await runTranslatorInQuickJs({
			url: "https://books.example.org/books/ddia?ref=top",
			title: "Fallback Title",
			html,
			translator,
		});

		expect(isQuickJsLoaded()).toBe(true);
		expect(res.ok).toBe(true);
		expect(res.detectedType).toBe("book");
		expect(res.translatorId).toBe("synthetic-book-001");
		expect(res.translatorLabel).toBe("Synthetic Book Catalog");
		expect(res.items).toHaveLength(1);

		const book = res.items![0]!;
		expect(book.itemType).toBe("book");
		expect(book.title).toBe("Designing Data-Intensive Applications & Systems");
		expect(book.ISBN).toBe("9781449373320");
		expect(book.DOI).toBe("10.1000/ddia.2017");
		expect(book.date).toBe("2017-03-16");
		expect(book.publisher).toBe("O'Reilly Media");
		expect(book.abstractNote).toBe("Reliable, scalable, and maintainable systems.");
		expect(book.tags).toEqual(["Distributed Systems", "Databases"]);
		expect(book.creators).toEqual([
			{ firstName: "Martin", lastName: "Kleppmann", creatorType: "author" },
			{ firstName: "Ada", lastName: "Lovelace", creatorType: "author" },
		]);
		expect(book.extra).toBe("canonical:https://books.example.org/books/ddia");
	});

	test("supports JSON-LD scripts, positional XPath predicates, and async microtask doWeb()", async () => {
		const html = `<html><head>
			<title>Async Paper</title>
			<script type="application/ld+json">{"@type":"ScholarlyArticle","headline":"Async QuickJS Metadata"}</script>
		</head><body>
			<table><tr><td>DOI</td><td>10.1038/s41586-024-00001-x</td></tr></table>
		</body></html>`;

		const translator = makeCachedTranslator(
			{ translatorID: "async-paper-001", label: "Async Paper" },
			`
function detectWeb(doc) {
	return doc.querySelector('script[type="application/ld+json"]') ? "journalArticle" : false;
}
async function doWeb(doc, url) {
	const script = doc.querySelector('script[type="application/ld+json"]');
	const data = JSON.parse(script.textContent);
	await Promise.resolve();
	const item = new Zotero.Item("journalArticle");
	item.title = data.headline;
	item.DOI = ZU.xpathText(doc, "//tr/td[2]");
	item.url = url;
	item.complete();
}
`,
		);

		const res = await runTranslatorInQuickJs({
			url: "https://journal.example.org/articles/1",
			title: "Fallback",
			html,
			translator,
		});

		expect(res.ok).toBe(true);
		expect(res.detectedType).toBe("journalArticle");
		expect(res.items).toHaveLength(1);
		expect(res.items![0]).toMatchObject({
			itemType: "journalArticle",
			title: "Async QuickJS Metadata",
			DOI: "10.1038/s41586-024-00001-x",
		});
	});

	test("returns empty items without invoking doWeb when detectWeb returns false or null", async () => {
		const translatorFalse = makeCachedTranslator(
			{ translatorID: "no-match-false", label: "No Match False" },
			`
function detectWeb() { return false; }
function doWeb() { throw new Error("doWeb must NOT run when detectWeb returns false"); }
`,
		);
		const translatorNull = makeCachedTranslator(
			{ translatorID: "no-match-null", label: "No Match Null" },
			`
function detectWeb() { return null; }
function doWeb() { throw new Error("doWeb must NOT run when detectWeb returns null"); }
`,
		);

		const resFalse = await runTranslatorInQuickJs({
			url: "https://example.org/home",
			title: "Home",
			html: "<html><body>Home</body></html>",
			translator: translatorFalse,
		});
		expect(resFalse).toEqual({
			ok: true,
			items: [],
			detectedType: null,
			translatorId: "no-match-false",
			translatorLabel: "No Match False",
		});

		const resNull = await runTranslatorInQuickJs({
			url: "https://example.org/home",
			title: "Home",
			html: "<html><body>Home</body></html>",
			translator: translatorNull,
		});
		expect(resNull).toEqual({
			ok: true,
			items: [],
			detectedType: null,
			translatorId: "no-match-null",
			translatorLabel: "No Match Null",
		});
	});

	test("aborts infinite loops cleanly via interrupt timeout without hanging or leaking handles", async () => {
		const loopInDetect = makeCachedTranslator(
			{ translatorID: "loop-detect", label: "Loop Detect" },
			`function detectWeb() { while (true) {} }`,
		);
		const loopInDoWeb = makeCachedTranslator(
			{ translatorID: "loop-doweb", label: "Loop DoWeb" },
			`function detectWeb() { return "webpage"; }\nfunction doWeb() { while (true) {} }`,
		);

		const t0 = Date.now();
		const res1 = await runTranslatorInQuickJs(
			{
				url: "https://example.org/hang1",
				title: "Hang 1",
				html: "<html></html>",
				translator: loopInDetect,
			},
			{ timeoutMs: 80 },
		);
		const elapsed1 = Date.now() - t0;

		expect(res1.ok).toBe(false);
		expect(res1.items).toEqual([]);
		expect(res1.error).toMatch(/timed out/i);
		expect(elapsed1).toBeLessThan(2_000);

		const res2 = await runTranslatorInQuickJs(
			{
				url: "https://example.org/hang2",
				title: "Hang 2",
				html: "<html></html>",
				translator: loopInDoWeb,
			},
			{ timeoutMs: 80 },
		);
		expect(res2.ok).toBe(false);
		expect(res2.items).toEqual([]);
		expect(res2.error).toMatch(/timed out/i);

		// Sandbox remains completely healthy after timeout aborts
		const healthy = makeCachedTranslator(
			{ translatorID: "healthy-after-timeout", label: "Healthy" },
			`function detectWeb() { return "webpage"; }\nfunction doWeb(doc) { var i = new Zotero.Item("webpage"); i.title = doc.title; i.complete(); }`,
		);
		const res3 = await runTranslatorInQuickJs({
			url: "https://example.org/ok",
			title: "Still Healthy",
			html: "<html><head><title>Still Healthy</title></head></html>",
			translator: healthy,
		});
		expect(res3.ok).toBe(true);
		expect(res3.items?.[0]?.title).toBe("Still Healthy");
	});

	test("catches syntax errors, runtime exceptions, and stack/memory exhaustion cleanly", async () => {
		const syntaxBroken = makeCachedTranslator(
			{ translatorID: "syntax-err", label: "Syntax Error" },
			`function detectWeb( { broken syntax`,
		);
		const runtimeBroken = makeCachedTranslator(
			{ translatorID: "runtime-err", label: "Runtime Error" },
			`function detectWeb() { return "book"; }\nfunction doWeb() { throw new TypeError("unexpected null node"); }`,
		);
		const stackOverflow = makeCachedTranslator(
			{ translatorID: "stack-err", label: "Stack Overflow" },
			`function detectWeb() { return "book"; }\nfunction recurse(n) { return recurse(n + 1); }\nfunction doWeb() { recurse(0); }`,
		);

		const r1 = await runTranslatorInQuickJs({
			url: "https://example.org/1",
			title: "1",
			translator: syntaxBroken,
		});
		expect(r1.ok).toBe(false);
		expect(r1.items).toEqual([]);
		expect(r1.error).toBeTruthy();

		const r2 = await runTranslatorInQuickJs({
			url: "https://example.org/2",
			title: "2",
			translator: runtimeBroken,
		});
		expect(r2.ok).toBe(false);
		expect(r2.items).toEqual([]);
		expect(r2.error).toContain("unexpected null node");

		const r3 = await runTranslatorInQuickJs(
			{
				url: "https://example.org/3",
				title: "3",
				translator: stackOverflow,
			},
			{ maxStackSizeBytes: 64 * 1024 },
		);
		expect(r3.ok).toBe(false);
		expect(r3.items).toEqual([]);
		expect(r3.error).toBeTruthy();
	});

	test("supports createQuickJsTranslatorRunner with explicit WASM binary bytes", async () => {
		const wasmPath = resolve(
			EXT_ROOT,
			"node_modules/@jitl/quickjs-wasmfile-release-sync/dist/emscripten-module.wasm",
		);
		const wasmBytes = readFileSync(wasmPath);
		const wasmArrayBuffer = wasmBytes.buffer.slice(
			wasmBytes.byteOffset,
			wasmBytes.byteOffset + wasmBytes.byteLength,
		);

		const runner = createQuickJsTranslatorRunner({
			wasmBinary: wasmArrayBuffer,
			timeoutMs: 1_500,
		});
		const translator = makeCachedTranslator(
			{ translatorID: "binary-wasm-test", label: "Binary WASM Test" },
			`
function detectWeb() { return "journalArticle"; }
function doWeb(doc) {
	var item = new Zotero.Item("journalArticle");
	item.title = doc.querySelector("h1").textContent;
	item.complete();
}
`,
		);
		const res = await runner({
			url: "https://example.org/paper",
			title: "Paper",
			html: "<html><body><h1>Loaded From Direct WASM Bytes</h1></body></html>",
			translator,
		});
		expect(res.ok).toBe(true);
		expect(res.items?.[0]?.title).toBe("Loaded From Direct WASM Bytes");
	});

	test("TranslatorManager.executeIfAvailable uses QuickJS-WASM by default and respects overrides", async () => {
		const storage = createMemoryStorage();
		const manager = new TranslatorManager({ storage });
		const translator = makeCachedTranslator(
			{ translatorID: "mgr-default", label: "Manager Default" },
			`
function detectWeb() { return "newspaperArticle"; }
function doWeb(doc) {
	var item = new Zotero.Item("newspaperArticle");
	item.title = ZU.xpathText(doc, "//h1");
	item.complete();
}
`,
		);

		// Default: executes inside QuickJS-WASM automatically
		const defaultRes = await manager.executeIfAvailable({
			url: "https://example.org/news/1",
			title: "News",
			html: "<html><body><h1>Headline From QuickJS</h1></body></html>",
			translator,
		});
		expect(defaultRes).toMatchObject({
			ok: true,
			detectedType: "newspaperArticle",
			translatorId: "mgr-default",
			translatorLabel: "Manager Default",
			items: [{ itemType: "newspaperArticle", title: "Headline From QuickJS" }],
		});

		// Global setTranslatorJsRunner override takes precedence over default QuickJS-WASM
		setTranslatorJsRunner(async () => ({
			ok: true,
			items: [{ itemType: "book", title: "Global Override" }],
		}));
		const globalRes = await manager.executeIfAvailable({
			url: "https://example.org/news/1",
			title: "News",
			html: "<html><body><h1>Headline From QuickJS</h1></body></html>",
			translator,
		});
		expect(globalRes).toEqual({
			ok: true,
			items: [{ itemType: "book", title: "Global Override" }],
		});

		// Per-instance runTranslatorJs override takes precedence over both
		const instanceManager = new TranslatorManager({
			storage,
			runTranslatorJs: async () => ({
				ok: true,
				items: [{ itemType: "thesis", title: "Instance Override" }],
			}),
		});
		const instanceRes = await instanceManager.executeIfAvailable({
			url: "https://example.org/news/1",
			title: "News",
			html: "<html><body><h1>Headline From QuickJS</h1></body></html>",
			translator,
		});
		expect(instanceRes).toEqual({
			ok: true,
			items: [{ itemType: "thesis", title: "Instance Override" }],
		});
	});
});
