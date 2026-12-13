// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import { buildExtension } from "../build.ts";
import { installBackgroundListeners, transport } from "../src/background.ts";
import { isCiteShortcutEvent } from "../src/gdocs_cite.ts";
import {
	ZN_BIB_END_MARKER,
	ZN_BIB_START_MARKER,
	decodeZnCiteHref,
	encodeZnCiteHref,
	extractCitationAnchorsFromHtml,
	htmlToPlainText,
	isGoogleDocsDocumentUrl,
	refreshHtmlWithFormattedClusters,
	wrapCitationHtmlWithAnchor,
	type GdocsCiteItem,
} from "../src/gdocs_cite_core.ts";
import { ZincTransport } from "../src/transport.ts";
import {
	DEFAULT_SETTINGS,
	type ChromeApi,
	type ChromeMessageSender,
} from "../src/types.ts";

const EXT_ROOT = resolve(import.meta.dir, "..");

// ---------------------------------------------------------------------------
// 1. `#zn-cite:v1:` Codec Tests
// ---------------------------------------------------------------------------

describe("gdocs_cite_core — #zn-cite:v1: anchor codec", () => {
	test("round-trips a single basic item", () => {
		const items: GdocsCiteItem[] = [{ key: "ABCD1234" }];
		const href = encodeZnCiteHref(items);
		expect(href).toBe("#zn-cite:v1:ABCD1234");
		expect(decodeZnCiteHref(href)).toEqual(items);
	});

	test("encodes and decodes multi-item clusters with all optional fields", () => {
		const items: GdocsCiteItem[] = [
			{
				key: "ITEM_01",
				id: "csl-1",
				locator: "42-48",
				label: "chapter",
				prefix: "see ",
				suffix: " for review",
				suppressAuthor: true,
			},
			{
				key: "ITEM_02",
				locator: "15",
				label: "page", // omitted in wire format
				authorOnly: true,
			},
		];

		const href = encodeZnCiteHref(items);
		expect(href).toBe(
			"#zn-cite:v1:ITEM_01|id=csl-1|loc=42-48|lbl=chapter|pre=see%20|suf=%20for%20review|sa=1;ITEM_02|loc=15|ao=1",
		);
		expect(href).not.toContain("lbl=page");

		expect(decodeZnCiteHref(href)).toEqual([
			{
				key: "ITEM_01",
				id: "csl-1",
				locator: "42-48",
				label: "chapter",
				prefix: "see ",
				suffix: " for review",
				suppressAuthor: true,
			},
			{
				key: "ITEM_02",
				locator: "15",
				authorOnly: true,
			},
		]);
	});

	test("decodes %7C and %7c escaped pipes and preserves literal pipes inside values", () => {
		const escapedUpper =
			"#zn-cite:v1:KEY1%7Cid=ref1%7Cloc=12-15%7Clbl=section%7Cpre=a%20%7C%20b%7Csuf=%20ff.%7Csa=1%7Cao=1";
		expect(decodeZnCiteHref(escapedUpper)).toEqual([
			{
				key: "KEY1",
				id: "ref1",
				locator: "12-15",
				label: "section",
				prefix: "a | b",
				suffix: " ff.",
				suppressAuthor: true,
				authorOnly: true,
			},
		]);

		const escapedLower = "#zn-cite:v1:KEY2%7cloc=7%7csa=1;KEY3%7cao=1";
		expect(decodeZnCiteHref(escapedLower)).toEqual([
			{ key: "KEY2", locator: "7", suppressAuthor: true },
			{ key: "KEY3", authorOnly: true },
		]);
	});

	test("accepts Google Docs prepended full document URLs and Google redirect URLs", () => {
		const gdocsHref =
			"https://docs.google.com/document/d/1AbC_dEf123/edit#zn-cite:v1:SMITH2020%7Cloc=99;JONES2021%7Cpre=cf.%20";
		expect(decodeZnCiteHref(gdocsHref)).toEqual([
			{ key: "SMITH2020", locator: "99" },
			{ key: "JONES2021", prefix: "cf. " },
		]);

		const googleRedirect =
			"https://www.google.com/url?q=https%3A%2F%2Fdocs.google.com%2Fdocument%2Fd%2Fabc%2Fedit%23zn-cite%3Av1%3AKEY9%257Cloc%3D3&sa=D";
		expect(decodeZnCiteHref(googleRedirect)).toEqual([{ key: "KEY9", locator: "3" }]);
	});

	test("percent-encodes special delimiters and unicode characters safely", () => {
		const items: GdocsCiteItem[] = [
			{
				key: "key/with spaces&chars",
				prefix: "e.g.; a=b | ",
				suffix: " — Müller",
			},
		];
		const href = encodeZnCiteHref(items);
		expect(decodeZnCiteHref(href)).toEqual(items);
	});

	test("returns null for non-citation or empty hrefs", () => {
		expect(decodeZnCiteHref("")).toBeNull();
		expect(decodeZnCiteHref("#zn-cite:v1:")).toBeNull();
		expect(decodeZnCiteHref("#zn-cite:v1:;;;")).toBeNull();
		expect(decodeZnCiteHref("#zn-bib:start")).toBeNull();
		expect(decodeZnCiteHref("https://example.com/paper#section-2")).toBeNull();
	});
});

// ---------------------------------------------------------------------------
// 2. HTML Wrapping, Extraction & Refresh Tests
// ---------------------------------------------------------------------------

describe("gdocs_cite_core — HTML wrapping, extraction, and document refresh", () => {
	test("wrapCitationHtmlWithAnchor emits transparent #zn-cite:v1: anchor", () => {
		const html = wrapCitationHtmlWithAnchor("(Smith <i>et al.</i>, 2020)", [
			{ key: "AAAA1111", locator: "12" },
		]);
		expect(html).toBe(
			'<a href="#zn-cite:v1:AAAA1111|loc=12" style="color:inherit;text-decoration:none;">(Smith <i>et al.</i>, 2020)</a>',
		);
	});

	test("extractCitationAnchorsFromHtml finds all citation anchors in document order", () => {
		const docHtml = [
			"<p>Intro with <a href=\"https://example.com\">regular link</a> and ",
			wrapCitationHtmlWithAnchor("(1)", [{ key: "AAA1" }]),
			".</p>",
			'<p>Second paragraph <a style="text-decoration:none;" href="https://docs.google.com/document/d/doc1/edit#zn-cite:v1:BBB2%7Cloc=5;CCC3"><span>(2, 3)</span></a> end.</p>',
		].join("");

		const anchors = extractCitationAnchorsFromHtml(docHtml);
		expect(anchors).toHaveLength(2);
		expect(anchors[0]!.index).toBe(0);
		expect(anchors[0]!.innerHtml).toBe("(1)");
		expect(anchors[0]!.items).toEqual([{ key: "AAA1" }]);
		expect(anchors[0]!.canonicalHref).toBe("#zn-cite:v1:AAA1");

		expect(anchors[1]!.index).toBe(1);
		expect(anchors[1]!.innerHtml).toBe("<span>(2, 3)</span>");
		expect(anchors[1]!.items).toEqual([{ key: "BBB2", locator: "5" }, { key: "CCC3" }]);
		expect(anchors[1]!.canonicalHref).toBe("#zn-cite:v1:BBB2|loc=5;CCC3");
	});

	test("refreshHtmlWithFormattedClusters renumbers reordered citations and appends bibliography when absent", () => {
		const before =
			"<p>First " +
			wrapCitationHtmlWithAnchor("[2]", [{ key: "SECOND" }]) +
			" then " +
			wrapCitationHtmlWithAnchor("[1]", [{ key: "FIRST" }]) +
			" with <b>bold</b> prose.</p>";

		const bib = '<div class="csl-bib-body"><div class="csl-entry">1. Second Ref.</div><div class="csl-entry">2. First Ref.</div></div>';
		const result = refreshHtmlWithFormattedClusters(before, ["[1]", "[2]"], bib);

		expect(result.replacedCount).toBe(2);
		expect(result.updatedBibliography).toBe(true);
		expect(result.html).toContain(
			'<a href="#zn-cite:v1:SECOND" style="color:inherit;text-decoration:none;">[1]</a>',
		);
		expect(result.html).toContain(
			'<a href="#zn-cite:v1:FIRST" style="color:inherit;text-decoration:none;">[2]</a>',
		);
		expect(result.html).toContain("with <b>bold</b> prose.");
		expect(result.html).toContain(`${ZN_BIB_START_MARKER}${bib}${ZN_BIB_END_MARKER}`);
	});

	test("refreshHtmlWithFormattedClusters updates existing #zn-bib:start..end anchor block", () => {
		const html = [
			'<p>Body <a href="https://docs.google.com/document/d/abc/edit#zn-cite:v1:K1%7Cloc=4" style="color:inherit;">(Old, 2020)</a>.</p>',
			'<a href="https://docs.google.com/document/d/abc/edit#zn-bib:start" style="display:none;"></a>',
			'<div class="csl-bib-body">OLD BIBLIOGRAPHY</div>',
			'<a href="https://docs.google.com/document/d/abc/edit#zn-bib:end" style="display:none;"></a>',
			"<p>Appendix stays intact.</p>",
		].join("\n");

		const newBib = '<div class="csl-bib-body">NEW BIBLIOGRAPHY</div>';
		const res = refreshHtmlWithFormattedClusters(html, ["(Smith, 2020, p. 4)"], newBib);

		expect(res.replacedCount).toBe(1);
		expect(res.updatedBibliography).toBe(true);
		expect(res.html).toContain(
			'<a href="#zn-cite:v1:K1|loc=4" style="color:inherit;">(Smith, 2020, p. 4)</a>',
		);
		expect(res.html).not.toContain("OLD BIBLIOGRAPHY");
		expect(res.html).toContain(`${ZN_BIB_START_MARKER}${newBib}${ZN_BIB_END_MARKER}`);
		expect(res.html).toContain("<p>Appendix stays intact.</p>");
	});

	test("refreshHtmlWithFormattedClusters tolerates HTML comment bibliography markers", () => {
		const html = [
			"<p>Text " + wrapCitationHtmlWithAnchor("(A)", [{ key: "K1" }]) + "</p>",
			"<!--zn-bib:start--><div>Old Comment Bib</div><!--zn-bib:end-->",
		].join("\n");

		const res = refreshHtmlWithFormattedClusters(html, ["(A, 2025)"], "<div>Fresh Bib</div>");
		expect(res.replacedCount).toBe(1);
		expect(res.updatedBibliography).toBe(true);
		expect(res.html).not.toContain("Old Comment Bib");
		expect(res.html).toContain(`${ZN_BIB_START_MARKER}<div>Fresh Bib</div>${ZN_BIB_END_MARKER}`);
	});

	test("refreshHtmlWithFormattedClusters inserts bibliography before </body> when present and skips when empty", () => {
		const html = `<html><body><p>${wrapCitationHtmlWithAnchor("(1)", [{ key: "K1" }])}</p></body></html>`;

		const noBib = refreshHtmlWithFormattedClusters(html, ["(Smith, 2024)"]);
		expect(noBib.replacedCount).toBe(1);
		expect(noBib.updatedBibliography).toBe(false);
		expect(noBib.html).not.toContain("#zn-bib:start");

		const withBib = refreshHtmlWithFormattedClusters(html, ["(Smith, 2024)"], "<p>Smith (2024).</p>");
		expect(withBib.updatedBibliography).toBe(true);
		expect(withBib.html.indexOf("#zn-bib:end")).toBeLessThan(withBib.html.indexOf("</body>"));
	});

	test("htmlToPlainText strips tags and decodes basic entities", () => {
		expect(htmlToPlainText("<p>(Smith <i>et al.</i>, 2020 &amp; 2021)</p>")).toBe(
			"(Smith et al., 2020 & 2021)",
		);
	});
});

// ---------------------------------------------------------------------------
// 3. Google Docs URL & Shortcut Matching Tests
// ---------------------------------------------------------------------------

describe("gdocs_cite_core — isGoogleDocsDocumentUrl & shortcut matching", () => {
	test("matches only https Google Docs document URLs", () => {
		expect(isGoogleDocsDocumentUrl("https://docs.google.com/document/d/1AbCdEfGh/edit")).toBe(true);
		expect(isGoogleDocsDocumentUrl("https://docs.google.com/document/u/0/d/1AbCdEfGh/edit")).toBe(true);
		expect(isGoogleDocsDocumentUrl("https://docs.google.com/document/u/2/d/1AbCdEfGh/preview?usp=sharing")).toBe(true);

		expect(isGoogleDocsDocumentUrl("https://docs.google.com/document/")).toBe(false);
		expect(isGoogleDocsDocumentUrl("https://docs.google.com/document/u/0/")).toBe(false);
		expect(isGoogleDocsDocumentUrl("https://docs.google.com/document/d/")).toBe(false);
		expect(isGoogleDocsDocumentUrl("https://docs.google.com/spreadsheets/d/1AbCdEfGh/edit")).toBe(false);
		expect(isGoogleDocsDocumentUrl("https://docs.google.com/presentation/d/1AbCdEfGh/edit")).toBe(false);
		expect(isGoogleDocsDocumentUrl("http://docs.google.com/document/d/1AbCdEfGh/edit")).toBe(false);
		expect(isGoogleDocsDocumentUrl("https://evil.example/https://docs.google.com/document/d/123/edit")).toBe(false);
		expect(isGoogleDocsDocumentUrl("")).toBe(false);
		expect(isGoogleDocsDocumentUrl("not a url")).toBe(false);
	});

	test("isCiteShortcutEvent matches Ctrl+Alt+C and Cmd+Shift+C only", () => {
		expect(
			isCiteShortcutEvent({ ctrlKey: true, altKey: true, metaKey: false, shiftKey: false, key: "c" }),
		).toBe(true);
		expect(
			isCiteShortcutEvent({ ctrlKey: false, altKey: false, metaKey: true, shiftKey: true, key: "C" }),
		).toBe(true);
		expect(
			isCiteShortcutEvent({ ctrlKey: true, altKey: false, metaKey: false, shiftKey: false, key: "c" }),
		).toBe(false);
		expect(
			isCiteShortcutEvent({ ctrlKey: false, altKey: false, metaKey: true, shiftKey: false, key: "c" }),
		).toBe(false);
	});
});

// ---------------------------------------------------------------------------
// 4. ZincTransport Citation RPCs
// ---------------------------------------------------------------------------

describe("ZincTransport — citeSearch, citeStyles, citeDocument", () => {
	test("calls /api/cite/search, /api/cite/styles, and /api/cite/document over Desktop HTTP", async () => {
		const calls: Array<{ url: string; method: string; body?: unknown }> = [];
		const mockFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
			const url = String(input);
			const method = init?.method ?? "GET";
			const parsedBody =
				typeof init?.body === "string" ? JSON.parse(init.body) : undefined;
			calls.push({ url, method, body: parsedBody });

			if (url.endsWith("/api/health")) {
				return new Response(JSON.stringify({ ok: true, version: "0.5.0" }), { status: 200 });
			}
			if (url.includes("/api/cite/search")) {
				return new Response(
					JSON.stringify({
						query: "smith",
						total: 1,
						items: [
							{
								key: "AAAA1111",
								title: "Neural Scaling Laws",
								creators: "Smith, J.",
								year: "2024",
								publication: "Nature",
								citekey: "smith2024",
							},
						],
					}),
					{ status: 200 },
				);
			}
			if (url.endsWith("/api/cite/styles")) {
				return new Response(
					JSON.stringify([
						{ id: "apa", title: "APA 7th", category: "author-date" },
						{ id: "vancouver", title: "Vancouver", category: "numeric" },
					]),
					{ status: 200 },
				);
			}
			if (url.endsWith("/api/cite/document")) {
				return new Response(
					JSON.stringify({
						engine: "citeproc-rs",
						citations: ["(Smith, 2024, p. 12)"],
						bibliography: '<div class="csl-bib-body">Smith, J. (2024).</div>',
						citationCount: 1,
					}),
					{ status: 200 },
				);
			}
			return new Response("not found", { status: 404 });
		}) as unknown as typeof fetch;

		const tr = new ZincTransport({ fetch: mockFetch });
		const searchRes = await tr.citeSearch(DEFAULT_SETTINGS, "smith", 10);
		expect(searchRes.ok).toBe(true);
		if (searchRes.ok) {
			expect(searchRes.data.items).toHaveLength(1);
			expect(searchRes.data.items[0]!.key).toBe("AAAA1111");
		}

		const stylesRes = await tr.citeStyles(DEFAULT_SETTINGS);
		expect(stylesRes.ok).toBe(true);
		if (stylesRes.ok) {
			expect(stylesRes.data.styles.map((s) => s.id)).toEqual(["apa", "vancouver"]);
		}

		const docRes = await tr.citeDocument(DEFAULT_SETTINGS, {
			style: "apa",
			format: "html",
			wantBibliography: true,
			citations: [{ id: "c0", items: [{ key: "AAAA1111", locator: "12", suppressAuthor: true }] }],
		});
		expect(docRes.ok).toBe(true);
		if (docRes.ok) {
			expect(docRes.data.citations).toEqual(["(Smith, 2024, p. 12)"]);
			expect(docRes.data.bibliography).toContain("Smith, J.");
		}

		const docCall = calls.find((c) => c.url.endsWith("/api/cite/document"));
		expect(docCall?.method).toBe("POST");
		expect(docCall?.body).toEqual({
			style: "apa",
			format: "html",
			wantBibliography: true,
			itemKeys: ["AAAA1111"],
			clusters: [
				{
					id: "c0",
					items: [{ id: "AAAA1111", locator: "12", "suppress-author": true }],
				},
			],
		});
	});

	test("falls back to 127.0.0.1:23119 when configured Desktop port is unreachable", async () => {
		const mockFetch = (async (input: RequestInfo | URL) => {
			const url = String(input);
			if (url.startsWith("http://127.0.0.1:23119/api/cite/styles")) {
				return new Response(JSON.stringify([{ id: "ieee", title: "IEEE" }]), { status: 200 });
			}
			throw new Error("ECONNREFUSED");
		}) as unknown as typeof fetch;

		const tr = new ZincTransport({
			fetch: mockFetch,
			connectNative: () => {
				throw new Error("no native host");
			},
			ensureBrowserDb: async () => {
				throw new Error("no browser db");
			},
		});

		const res = await tr.citeStyles(DEFAULT_SETTINGS);
		expect(res.ok).toBe(true);
		if (res.ok) {
			expect(res.data.styles).toEqual([{ id: "ieee", title: "IEEE" }]);
		}
	});

	test("returns clean { ok: false, error } without throwing when Desktop is completely offline", async () => {
		const mockFetch = (async () => {
			throw new Error("ECONNREFUSED");
		}) as unknown as typeof fetch;

		const tr = new ZincTransport({
			fetch: mockFetch,
			connectNative: () => {
				throw new Error("no native host");
			},
			ensureBrowserDb: async () => {
				throw new Error("no browser db");
			},
		});

		const res = await tr.citeDocument(DEFAULT_SETTINGS, {
			style: "apa",
			citations: [[{ key: "K1" }]],
		});
		expect(res.ok).toBe(false);
		if (!res.ok) {
			expect(res.error.length).toBeGreaterThan(0);
		}
	});
});

// ---------------------------------------------------------------------------
// 5. Background Handler Wiring (`zinc:gdocs:*`)
// ---------------------------------------------------------------------------

describe("background.ts — zinc:gdocs:cite* message handlers", () => {
	type Listener = (
		message: unknown,
		sender: ChromeMessageSender,
		sendResponse: (response?: unknown) => void,
	) => boolean | void;

	const EXT_ID = "gdocstestext00000000000000000000";
	let prevChrome: ChromeApi | undefined;
	let listeners: Listener[] = [];
	const origCiteSearch = transport.citeSearch.bind(transport);
	const origCiteStyles = transport.citeStyles.bind(transport);
	const origCiteDocument = transport.citeDocument.bind(transport);

	function dispatch(msg: unknown): Promise<{ handled: boolean; response: unknown }> {
		return new Promise((resolvePromise) => {
			const listener = listeners[listeners.length - 1]!;
			let answered = false;
			const ret = listener(msg, { id: EXT_ID }, (resp) => {
				answered = true;
				resolvePromise({ handled: true, response: resp });
			});
			if (!ret && !answered) {
				resolvePromise({ handled: false, response: undefined });
			}
		});
	}

	beforeEach(() => {
		prevChrome = globalThis.chrome;
		listeners = [];
		const storageData: Record<string, unknown> = {};
		globalThis.chrome = {
			runtime: {
				id: EXT_ID,
				getURL: (p: string) => `chrome-extension://${EXT_ID}/${p}`,
				connect: () => {
					throw new Error("unused");
				},
				connectNative: () => {
					throw new Error("unused");
				},
				sendMessage: async () => ({ ok: true }),
				onMessage: {
					addListener: (cb) => listeners.push(cb),
					removeListener: () => {},
				},
				onInstalled: {
					addListener: () => {},
					removeListener: () => {},
				},
			},
			storage: {
				local: {
					get: async () => ({ ...storageData }),
					set: async (items) => {
						Object.assign(storageData, items);
					},
					remove: async () => {},
				},
			},
			tabs: {
				query: async () => [],
				get: async () => ({ id: 1 }),
				create: async () => ({ id: 2 }),
				update: async () => ({ id: 1 }),
				sendMessage: async () => ({ ok: true }),
			},
		};
		installBackgroundListeners();
	});

	afterEach(() => {
		transport.citeSearch = origCiteSearch;
		transport.citeStyles = origCiteStyles;
		transport.citeDocument = origCiteDocument;
		globalThis.chrome = prevChrome;
	});

	test("routes zinc:gdocs:citeSearch, citeStyles, and citeDocument and returns { ok: true, data }", async () => {
		transport.citeSearch = (async (_settings, query, limit) => ({
			ok: true,
			data: {
				query: String(query),
				total: 1,
				items: [{ key: "X1", title: `Match for ${query} (${limit ?? 20})` }],
			},
		})) as typeof transport.citeSearch;

		transport.citeStyles = (async () => ({
			ok: true,
			data: { styles: [{ id: "apa", title: "APA" }] },
		})) as typeof transport.citeStyles;

		transport.citeDocument = (async (_settings, payload) => ({
			ok: true,
			data: {
				style: payload?.style ?? "apa",
				citations: ["(Author, 2025)"],
				bibliography: "<div>Author (2025).</div>",
				citationCount: 1,
			},
		})) as typeof transport.citeDocument;

		const sRes = await dispatch({ type: "zinc:gdocs:citeSearch", query: "liver", limit: 5 });
		expect(sRes.handled).toBe(true);
		expect(sRes.response).toEqual({
			ok: true,
			data: {
				query: "liver",
				total: 1,
				items: [{ key: "X1", title: "Match for liver (5)" }],
			},
		});

		const stRes = await dispatch({ type: "zinc:gdocs:citeStyles" });
		expect(stRes.handled).toBe(true);
		expect(stRes.response).toEqual({
			ok: true,
			data: { styles: [{ id: "apa", title: "APA" }] },
		});

		const dRes = await dispatch({
			type: "zinc:gdocs:citeDocument",
			style: "apa",
			format: "html",
			wantBibliography: true,
			citations: [{ id: "c0", items: [{ key: "X1" }] }],
		});
		expect(dRes.handled).toBe(true);
		expect(dRes.response).toEqual({
			ok: true,
			data: {
				style: "apa",
				citations: ["(Author, 2025)"],
				bibliography: "<div>Author (2025).</div>",
				citationCount: 1,
			},
		});
	});

	test("catches transport failures cleanly and returns { ok: false, error } when Desktop is offline", async () => {
		transport.citeSearch = (async () => {
			throw new Error("Desktop unreachable");
		}) as typeof transport.citeSearch;
		transport.citeStyles = (async () => ({
			ok: false,
			error: "Zinc Desktop is offline.",
		})) as typeof transport.citeStyles;
		transport.citeDocument = (async () => {
			throw new Error("Connection reset");
		}) as typeof transport.citeDocument;

		const sRes = await dispatch({ type: "zinc:gdocs:citeSearch", query: "test" });
		expect(sRes.handled).toBe(true);
		expect(sRes.response).toEqual({ ok: false, error: "Desktop unreachable" });

		const stRes = await dispatch({ type: "zinc:gdocs:citeStyles" });
		expect(stRes.handled).toBe(true);
		expect(stRes.response).toEqual({ ok: false, error: "Zinc Desktop is offline." });

		const dRes = await dispatch({
			type: "zinc:gdocs:citeDocument",
			style: "vancouver",
			citations: [],
		});
		expect(dRes.handled).toBe(true);
		expect(dRes.response).toEqual({ ok: false, error: "Connection reset" });
	});
});

// ---------------------------------------------------------------------------
// 6. Manifest Scoping & Cross-Browser Build Verification
// ---------------------------------------------------------------------------

describe("manifest.json & build.ts — Google Docs citation content script", () => {
	test("manifest scopes gdocs_cite.js strictly to https://docs.google.com/document/* at document_idle", () => {
		const manifest = JSON.parse(readFileSync(resolve(EXT_ROOT, "manifest.json"), "utf8")) as {
			content_scripts?: Array<{ matches?: string[]; js?: string[]; run_at?: string }>;
		};
		const gdocsEntry = manifest.content_scripts?.find((cs) => cs.js?.includes("gdocs_cite.js"));
		expect(gdocsEntry).toBeDefined();
		expect(gdocsEntry?.matches).toEqual(["https://docs.google.com/document/*"]);
		expect(gdocsEntry?.run_at).toBe("document_idle");
	});

	test("buildExtension bundles gdocs_cite.js for both Chrome and Firefox targets", async () => {
		const tmpRoot = mkdtempSync(join(tmpdir(), "zinc-ext-gdocs-build-"));
		try {
			const chromeDir = join(tmpRoot, "chrome");
			const firefoxDir = join(tmpRoot, "firefox");
			await buildExtension({ outDir: chromeDir, readerOnly: false, firefox: false, minify: false });
			await buildExtension({ outDir: firefoxDir, readerOnly: false, firefox: true, minify: false });

			expect(existsSync(join(chromeDir, "gdocs_cite.js"))).toBe(true);
			expect(existsSync(join(firefoxDir, "gdocs_cite.js"))).toBe(true);
		} finally {
			rmSync(tmpRoot, { recursive: true, force: true });
		}
	});
});
