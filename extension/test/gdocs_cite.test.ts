// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import { buildExtension } from "../build.ts";
import { installBackgroundListeners, loadSettings, saveSettings, transport } from "../src/background.ts";
import { isCiteShortcutEvent } from "../src/gdocs_cite.ts";
import {
	BUILTIN_CITE_STYLES,
	ZN_BIB_END_MARKER,
	ZN_BIB_START_MARKER,
	decodeZnCiteHref,
	encodeZnCiteHref,
	extractCitationAnchorsFromHtml,
	formatCitationDocumentLocal,
	htmlToPlainText,
	isGoogleDocsDocumentUrl,
	isSupportedWebEditorUrl,
	isWordOnlineDocumentUrl,
	refreshHtmlWithFormattedClusters,
	shouldMountInCurrentFrame,
	wrapCitationHtmlWithAnchor,
	type GdocsCiteItem,
	type LocalCiteItemRecord,
} from "../src/gdocs_cite_core.ts";
import {
	DEFAULT_SETTINGS as OPTIONS_DEFAULT_SETTINGS,
	initOptions,
	validateSettings,
} from "../src/options/options.ts";
import { encodeBase64, encodeUtf8 } from "../src/protocol.ts";
import { ZincTransport } from "../src/transport.ts";
import {
	DEFAULT_SETTINGS,
	type ChromeApi,
	type ChromeMessageSender,
	type ExtensionSettings,
	type PortLike,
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

	test("isWordOnlineDocumentUrl & isSupportedWebEditorUrl match Word Online / SharePoint Word and reject Excel, PowerPoint, plain SharePoint, and other sites", () => {
		// Accepted Word for the Web / Office Online URLs
		expect(isWordOnlineDocumentUrl("https://word.cloud.microsoft/")).toBe(true);
		expect(isWordOnlineDocumentUrl("https://word.cloud.microsoft/open/onedrive/?docId=abc")).toBe(true);
		expect(isWordOnlineDocumentUrl("https://onedrive.live.com/edit?id=12345&cid=abc")).toBe(true);
		expect(isWordOnlineDocumentUrl("https://onedrive.live.com/edit.aspx?resid=123&app=Word")).toBe(true);
		expect(
			isWordOnlineDocumentUrl(
				"https://contoso.sharepoint.com/:w:/r/sites/Research/_layouts/15/Doc.aspx?sourcedoc=%7B123%7D",
			),
		).toBe(true);
		expect(
			isWordOnlineDocumentUrl(
				"https://contoso-my.sharepoint.com/:w:/g/personal/alice/Ed12345?e=abc",
			),
		).toBe(true);
		expect(
			isWordOnlineDocumentUrl(
				"https://contoso.sharepoint.com/_layouts/15/Doc.aspx?sourcedoc=%7B123%7D&file=Manuscript.docx",
			),
		).toBe(true);
		expect(
			isWordOnlineDocumentUrl(
				"https://contoso.sharepoint.com/_layouts/15/WopiFrame.aspx?sourcedoc=%7B123%7D&file=Draft.doc",
			),
		).toBe(true);
		expect(
			isWordOnlineDocumentUrl(
				"https://contoso.sharepoint.com/sites/Lab/Shared%20Documents/Paper.docx",
			),
		).toBe(true);
		expect(
			isWordOnlineDocumentUrl(
				"https://word-edit.officeapps.live.com/we/wordeditorframe.aspx?ui=en-US",
			),
		).toBe(true);

		// Rejected: Excel, PowerPoint, OneNote, plain SharePoint sites/lists, HTTP, and random websites
		expect(isWordOnlineDocumentUrl("https://excel.cloud.microsoft/")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://powerpoint.cloud.microsoft/")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://onedrive.live.com/edit.aspx?resid=1&app=Excel")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://onedrive.live.com/edit?id=1&file=Budget.xlsx")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://onedrive.live.com/")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://contoso.sharepoint.com/")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://contoso.sharepoint.com/sites/Team/SitePages/Home.aspx")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://contoso.sharepoint.com/sites/Team/Lists/Tasks/AllItems.aspx")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://contoso.sharepoint.com/:x:/r/sites/Team/Sheet.xlsx")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://contoso.sharepoint.com/:p:/r/sites/Team/Deck.pptx")).toBe(false);
		expect(
			isWordOnlineDocumentUrl(
				"https://contoso.sharepoint.com/_layouts/15/Doc.aspx?sourcedoc=%7B123%7D&file=Data.xlsx",
			),
		).toBe(false);
		expect(
			isWordOnlineDocumentUrl(
				"https://contoso.sharepoint.com/_layouts/15/WopiFrame.aspx?sourcedoc=%7B123%7D&file=Slides.pptx",
			),
		).toBe(false);
		expect(isWordOnlineDocumentUrl("https://excel.officeapps.live.com/x/_layouts/xlviewerinternal.aspx")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://powerpoint.officeapps.live.com/p/PowerPointFrame.aspx")).toBe(false);
		expect(isWordOnlineDocumentUrl("http://word.cloud.microsoft/")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://example.com/paper.docx")).toBe(false);
		expect(isWordOnlineDocumentUrl("https://notion.so/my-doc")).toBe(false);
		expect(isWordOnlineDocumentUrl("")).toBe(false);

		// Combined supported web editor check
		expect(isSupportedWebEditorUrl("https://docs.google.com/document/d/1AbCdEfGh/edit")).toBe(true);
		expect(isSupportedWebEditorUrl("https://word.cloud.microsoft/open/onedrive/?docId=1")).toBe(true);
		expect(isSupportedWebEditorUrl("https://docs.google.com/spreadsheets/d/1AbCdEfGh/edit")).toBe(false);
		expect(isSupportedWebEditorUrl("https://contoso.sharepoint.com/:x:/r/Sheet.xlsx")).toBe(false);
		expect(isSupportedWebEditorUrl("https://github.com/ABorakati/zinc")).toBe(false);

		// Frame duplication guard: top frame mounts; wordeditorframe subframe mounts ONLY if top frame didn't match
		expect(shouldMountInCurrentFrame("https://docs.google.com/document/d/abc/edit", true)).toBe(true);
		expect(shouldMountInCurrentFrame("https://docs.google.com/document/d/abc/edit", false)).toBe(false);
		expect(
			shouldMountInCurrentFrame(
				"https://word-edit.officeapps.live.com/we/wordeditorframe.aspx?ui=en-US",
				true,
			),
		).toBe(true);
		expect(
			shouldMountInCurrentFrame(
				"https://word-edit.officeapps.live.com/we/wordeditorframe.aspx?ui=en-US",
				false,
				"https://word.cloud.microsoft/open/onedrive/?docId=1",
			),
		).toBe(false);
		expect(
			shouldMountInCurrentFrame(
				"https://word-edit.officeapps.live.com/we/wordeditorframe.aspx?ui=en-US",
				false,
				"https://contoso.sharepoint.com/:w:/r/sites/Lab/Doc.aspx",
			),
		).toBe(false);
		expect(
			shouldMountInCurrentFrame(
				"https://word-edit.officeapps.live.com/we/wordeditorframe.aspx?ui=en-US",
				false,
				"https://www.microsoft365.com/launch/word",
			),
		).toBe(true);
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
	test("manifest scopes gdocs_cite.js strictly to Google Docs + Word for the Web at document_idle", () => {
		const manifest = JSON.parse(readFileSync(resolve(EXT_ROOT, "manifest.json"), "utf8")) as {
			content_scripts?: Array<{
				matches?: string[];
				js?: string[];
				run_at?: string;
				all_frames?: boolean;
			}>;
		};
		const gdocsEntry = manifest.content_scripts?.find((cs) => cs.js?.includes("gdocs_cite.js"));
		expect(gdocsEntry).toBeDefined();
		expect(gdocsEntry?.matches).toEqual([
			"https://docs.google.com/document/*",
			"https://word.cloud.microsoft/*",
			"https://onedrive.live.com/edit*",
			"https://*.sharepoint.com/*",
			"https://*.officeapps.live.com/we/*",
		]);
		expect(gdocsEntry?.run_at).toBe("document_idle");
		expect(gdocsEntry?.all_frames).toBe(true);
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

// ---------------------------------------------------------------------------
// 7. Extension Settings & Options UI Wiring (gdocsSidebarEnabled, gdocsTheme)
// ---------------------------------------------------------------------------

describe("Google Docs Citation Sidebar settings & Options UI wiring", () => {
	const origDoc = (globalThis as { document?: unknown }).document;
	const origChrome = globalThis.chrome;

	afterEach(() => {
		(globalThis as { document?: unknown }).document = origDoc;
		globalThis.chrome = origChrome;
	});

	test("defaults gdocsSidebarEnabled to true and gdocsTheme to auto, validates overrides and rejects invalid themes", async () => {
		expect(DEFAULT_SETTINGS.gdocsSidebarEnabled).toBe(true);
		expect(DEFAULT_SETTINGS.gdocsTheme).toBe("auto");
		expect(OPTIONS_DEFAULT_SETTINGS.gdocsSidebarEnabled).toBe(true);
		expect(OPTIONS_DEFAULT_SETTINGS.gdocsTheme).toBe("auto");

		expect(validateSettings({})).toEqual({ ok: true, settings: OPTIONS_DEFAULT_SETTINGS });

		const darkOff = validateSettings({ gdocsSidebarEnabled: false, gdocsTheme: "dark" });
		expect(darkOff.ok).toBe(true);
		if (darkOff.ok) {
			expect(darkOff.settings.gdocsSidebarEnabled).toBe(false);
			expect(darkOff.settings.gdocsTheme).toBe("dark");
		}

		const lightOn = validateSettings({ gdocsSidebarEnabled: true, gdocsTheme: "light" });
		expect(lightOn.ok).toBe(true);
		if (lightOn.ok) {
			expect(lightOn.settings.gdocsTheme).toBe("light");
		}

		expect(validateSettings({ gdocsTheme: "solarized" as never }).ok).toBe(false);

		// Background storage round-trip preserves backward compatibility and sanitizes invalid values
		const store: Record<string, unknown> = {};
		globalThis.chrome = {
			storage: {
				local: {
					get: async () => ({ ...store }),
					set: async (items) => {
						Object.assign(store, items);
					},
					remove: async () => {},
				},
			},
		} as unknown as ChromeApi;

		expect(await loadSettings()).toEqual(DEFAULT_SETTINGS);
		await saveSettings({ gdocsSidebarEnabled: false, gdocsTheme: "dark" });
		const loaded = await loadSettings();
		expect(loaded.gdocsSidebarEnabled).toBe(false);
		expect(loaded.gdocsTheme).toBe("dark");
	});

	test("options.html includes Google Docs & Word for the Web Sidebar card with strict MV3 CSP and initOptions wires controls", async () => {
		const html = readFileSync(resolve(EXT_ROOT, "src/options/options.html"), "utf8");
		expect(html).toContain("Google Docs &amp; Word for the Web Sidebar");
		expect(html).toContain("Show right-edge citation sidebar in Google Docs &amp; Word for the Web");
		expect(html).toContain('id="gdocs-sidebar-enabled-toggle"');
		expect(html).toContain('id="gdocs-theme-select"');
		expect(html).toContain("Match Zinc Desktop / System");
		expect(html).toContain("Background Host");
		expect(html).toContain("Web-Only Browser Library");
		expect(html).not.toMatch(/\son[a-z]+\s*=/i);
		expect(html).not.toContain("Zotero Next");

		// Verify initOptions reads & persists gdocsSidebarEnabled + gdocsTheme
		const sentMessages: Array<Record<string, unknown>> = [];
		let savedSettings: ExtensionSettings = {
			...DEFAULT_SETTINGS,
			gdocsSidebarEnabled: false,
			gdocsTheme: "dark",
		};
		globalThis.chrome = {
			runtime: {
				sendMessage: (msg: Record<string, unknown>, cb?: (res: unknown) => void) => {
					sentMessages.push(msg);
					let reply: unknown = { ok: true };
					if (msg.type === "zinc:getSettings") {
						reply = { ok: true, settings: savedSettings };
					} else if (msg.type === "zinc:saveSettings") {
						savedSettings = msg.settings as ExtensionSettings;
						reply = { ok: true, settings: savedSettings };
					} else if (msg.type === "zinc:getState") {
						reply = { ok: true, mode: "desktop", collections: [], recentSaves: [] };
					} else if (msg.type === "zinc:getTranslatorStatus") {
						reply = { ok: true, status: { installed: false, availableCount: 0, indexedCount: 0, cachedCount: 0, cacheBytes: 0, stale: false } };
					}
					if (cb) cb(reply);
					return Promise.resolve(reply);
				},
			},
		} as unknown as ChromeApi;

		const nodes: Record<string, Record<string, any>> = {};
		const makeNode = (id = ""): Record<string, any> => ({
			id,
			value: "",
			checked: false,
			disabled: false,
			textContent: "",
			className: "",
			title: "",
			listeners: {} as Record<string, (ev?: unknown) => void>,
			addEventListener(evt: string, fn: (ev?: unknown) => void) {
				this.listeners[evt] = fn;
			},
			querySelector(sel: string) {
				if (sel.includes('name="mode"')) return nodes["mode-auto"];
				return null;
			},
			replaceChildren() {},
			appendChild() {},
		});
		nodes["mode-auto"] = { ...makeNode("mode-auto"), value: "auto", checked: true };
		(globalThis as { document?: unknown }).document = {
			getElementById: (id: string) => (nodes[id] ??= makeNode(id)),
			createElement: () => makeNode(),
		};

		await initOptions();

		expect(nodes["gdocs-sidebar-enabled-toggle"]!.checked).toBe(false);
		expect(nodes["gdocs-theme-select"]!.value).toBe("dark");

		// Flip controls in DOM and submit form
		nodes["gdocs-sidebar-enabled-toggle"]!.checked = true;
		nodes["gdocs-theme-select"]!.value = "light";
		nodes["options-form"]!.listeners.submit?.({ preventDefault() {} });
		for (let i = 0; i < 20; i++) await Promise.resolve();

		const saveCall = sentMessages.find((m) => m.type === "zinc:saveSettings") as
			| { settings?: ExtensionSettings }
			| undefined;
		expect(saveCall?.settings?.gdocsSidebarEnabled).toBe(true);
		expect(saveCall?.settings?.gdocsTheme).toBe("light");
	});
});

// ---------------------------------------------------------------------------
// 8. Local Citation Formatter (APA, Vancouver, IEEE, Chicago, Harvard, Nature, MLA)
// ---------------------------------------------------------------------------

describe("gdocs_cite_core — formatCitationDocumentLocal", () => {
	const items: Record<string, LocalCiteItemRecord> = {
		SMITH2020A: {
			data: {
				key: "SMITH2020A",
				itemType: "journalArticle",
				title: "Alpha Perfusion Study",
				creators: [{ creatorType: "author", firstName: "Alice", lastName: "Smith" }],
				date: "2020-03-10",
				publicationTitle: "The Lancet",
				volume: "395",
				issue: "10224",
				pages: "412-420",
				DOI: "10.1016/s0140-6736(20)00001-1",
			},
		},
		SMITH2020B: {
			data: {
				key: "SMITH2020B",
				itemType: "journalArticle",
				title: "Beta Perfusion Follow-up",
				creators: [{ creatorType: "author", firstName: "Alice", lastName: "Smith" }],
				date: "2020-09-14",
				publicationTitle: "BMJ",
				volume: "370",
				pages: "m3001",
			},
		},
		JONES2021: {
			data: {
				key: "JONES2021",
				itemType: "journalArticle",
				title: "Longitudinal Clinical Trials",
				creators: [
					{ creatorType: "author", firstName: "Bob", lastName: "Jones" },
					{ creatorType: "author", firstName: "Carol", lastName: "Patel" },
				],
				date: "2021",
				publicationTitle: "NEJM",
				volume: "384",
				issue: "12",
				pages: "1105-1114",
			},
		},
		CHEN2023: {
			data: {
				key: "CHEN2023",
				itemType: "journalArticle",
				title: "Multi-Center Registry Outcomes",
				creators: [
					{ creatorType: "author", firstName: "Wei", lastName: "Chen" },
					{ creatorType: "author", firstName: "Dana", lastName: "Lee" },
					{ creatorType: "author", firstName: "Omar", lastName: "Farooq" },
				],
				date: "2023",
				publicationTitle: "Nature Medicine",
				volume: "29",
				pages: "101-110",
			},
		},
	};

	test("formats APA 7th with 2020a/2020b disambiguation, locators, prefix/suffix, suppressAuthor, authorOnly, and sorted bibliography", () => {
		const res = formatCitationDocumentLocal(items, {
			style: "apa",
			format: "html",
			wantBibliography: true,
			clusters: [
				{
					id: "c0",
					items: [
						{ key: "SMITH2020A", locator: "415", prefix: "see " },
						{ key: "SMITH2020B", suffix: " for follow-up" },
					],
				},
				{
					id: "c1",
					items: [{ key: "JONES2021", locator: "1105-1108", suppressAuthor: true }],
				},
				{
					id: "c2",
					items: [{ key: "CHEN2023", authorOnly: true }],
				},
			],
		});

		expect(res.engine).toBe("zinc-local");
		expect(res.citationCount).toBe(3);
		expect(res.citations[0]).toBe("(see Smith, 2020a, p. 415; Smith, 2020b for follow-up)");
		expect(res.citations[1]).toBe("(2021, pp. 1105-1108)");
		expect(res.citations[2]).toBe("Chen et al.");
		expect(res.bibliography).toContain("Smith, A. (2020a). Alpha Perfusion Study. <i>The Lancet</i>");
		expect(res.bibliography).toContain("Smith, A. (2020b). Beta Perfusion Follow-up. <i>BMJ</i>");
		expect(res.bibliography).toContain("Jones, B., &amp; Patel, C. (2021).");
		// Bibliography is sorted alphabetically: Chen -> Jones -> Smith (2020a) -> Smith (2020b)
		expect(res.bibliography.indexOf("Chen, W.")).toBeLessThan(res.bibliography.indexOf("Jones, B."));
		expect(res.bibliography.indexOf("Jones, B.")).toBeLessThan(res.bibliography.indexOf("Smith, A. (2020a)"));
		expect(res.bibliography.indexOf("Smith, A. (2020a)")).toBeLessThan(
			res.bibliography.indexOf("Smith, A. (2020b)"),
		);
	});

	test("formats Vancouver, IEEE, and Nature with numeric numbering & reordering in document order", () => {
		// Reordered: JONES2021 first, then SMITH2020A, then CHEN2023; plus a multi-item cluster
		const vancouver = formatCitationDocumentLocal(items, {
			style: "vancouver",
			format: "html",
			wantBibliography: true,
			clusters: [
				{ items: [{ key: "JONES2021" }] },
				{ items: [{ key: "SMITH2020A" }] },
				{ items: [{ key: "JONES2021" }, { key: "SMITH2020A" }, { key: "CHEN2023" }] },
			],
		});

		expect(vancouver.citations).toEqual(["(1)", "(2)", "(1–3)"]);
		expect(vancouver.bibliography).toContain("1. Jones B, Patel C.");
		expect(vancouver.bibliography).toContain("2. Smith A.");
		expect(vancouver.bibliography).toContain("3. Chen W, Lee D, Farooq O.");
		expect(vancouver.bibliography.indexOf("1. Jones B")).toBeLessThan(
			vancouver.bibliography.indexOf("2. Smith A"),
		);

		const ieee = formatCitationDocumentLocal(items, {
			style: "ieee",
			format: "html",
			clusters: [{ items: [{ key: "SMITH2020A" }] }, { items: [{ key: "JONES2021" }] }],
		});
		expect(ieee.citations).toEqual(["[1]", "[2]"]);
		expect(ieee.bibliography).toContain('[1] A. Smith, "Alpha Perfusion Study,"');

		const nature = formatCitationDocumentLocal(items, {
			style: "nature",
			format: "html",
			clusters: [{ items: [{ key: "SMITH2020A" }, { key: "JONES2021" }] }],
		});
		expect(nature.citations).toEqual(["<sup>1,2</sup>"]);
	});

	test("supports Chicago author-date, Harvard, and MLA 9th", () => {
		const chicago = formatCitationDocumentLocal(items, {
			style: "chicago-author-date",
			clusters: [{ items: [{ key: "JONES2021", locator: "1107" }] }],
		});
		expect(chicago.citations).toEqual(["(Jones and Patel 2021, 1107)"]);

		const harvard = formatCitationDocumentLocal(items, {
			style: "harvard-cite-them-right",
			clusters: [{ items: [{ key: "CHEN2023", locator: "105" }] }],
		});
		expect(harvard.citations).toEqual(["(Chen <i>et al.</i>, 2023, p. 105)"]);

		const mla = formatCitationDocumentLocal(items, {
			style: "modern-language-association",
			clusters: [{ items: [{ key: "SMITH2020A", locator: "414" }] }],
		});
		expect(mla.citations).toEqual(["(Smith 414)"]);
	});
});

// ---------------------------------------------------------------------------
// 9. 3-Backend Connectivity (Desktop, Native Host, Browser WASM) & uiTheme()
// ---------------------------------------------------------------------------

function makeFakeFramedPort(
	name: string,
	version: string,
	handler: (req: { http: string; path: string }) => { status: number; body: unknown },
): { port: PortLike; calls: Array<{ http: string; path: string }> } {
	const calls: Array<{ http: string; path: string }> = [];
	const messageListeners = new Set<(message: unknown, port: PortLike) => void>();
	const disconnectListeners = new Set<(port: PortLike) => void>();

	const emit = (frame: unknown) => {
		for (const cb of messageListeners) cb(frame, port);
	};

	const port: PortLike = {
		name,
		onMessage: {
			addListener: (cb) => messageListeners.add(cb),
			removeListener: (cb) => messageListeners.delete(cb),
		},
		onDisconnect: {
			addListener: (cb) => disconnectListeners.add(cb),
			removeListener: (cb) => disconnectListeners.delete(cb),
		},
		disconnect: () => {
			for (const cb of disconnectListeners) cb(port);
		},
		postMessage: (raw: unknown) => {
			const msg = raw as Record<string, unknown>;
			if (msg.t === "hello") {
				queueMicrotask(() =>
					emit({ t: "hello", id: msg.id, version, db: ":memory:", pid: 1, proto: 2 }),
				);
				return;
			}
			if (msg.t === "req") {
				const http = String(msg.http ?? "GET");
				const path = String(msg.path ?? "");
				calls.push({ http, path });
				const result = handler({ http, path });
				const bytes = encodeUtf8(JSON.stringify(result.body));
				const b64 = encodeBase64(bytes);
				queueMicrotask(() => {
					emit({
						t: "res",
						id: msg.id,
						status: result.status,
						headers: { "content-type": "application/json" },
						n: 1,
					});
					emit({ t: "rc", id: msg.id, seq: 0, data: b64 });
				});
			}
		},
	};
	return { port, calls };
}

describe("ZincTransport — 3-backend citation connectivity & Desktop uiTheme()", () => {
	const mockLibraryHandler = ({ path }: { http: string; path: string }) => {
		if (path.startsWith("/api/cite/")) {
			return { status: 404, body: { error: "not implemented on this backend" } };
		}
		if (path.startsWith("/api/items/SMITH2020")) {
			return {
				status: 200,
				body: {
					data: {
						key: "SMITH2020",
						itemType: "journalArticle",
						title: "Perfusion Outcomes",
						creators: [{ creatorType: "author", firstName: "Alice", lastName: "Smith" }],
						date: "2020",
						publicationTitle: "The Lancet",
						volume: "395",
						pages: "412-420",
					},
				},
			};
		}
		if (path.startsWith("/api/items")) {
			return {
				status: 200,
				body: {
					total: 1,
					items: [
						{
							key: "SMITH2020",
							itemType: "journalArticle",
							title: "Perfusion Outcomes",
							creatorsSummary: "Smith, A.",
							year: 2020,
							publication: "The Lancet",
						},
					],
				},
			};
		}
		return { status: 404, body: { error: "not found" } };
	};

	test("cites via Native Host (zinc-host) by falling back to /api/items + formatCitationDocumentLocal on 404", async () => {
		const fakeNative = makeFakeFramedPort("org.zinc.connector_host", "0.5.0-host", mockLibraryHandler);
		const tr = new ZincTransport({
			fetch: (async () => {
				throw new Error("Desktop offline");
			}) as unknown as typeof fetch,
			connectNative: () => fakeNative.port,
			ensureBrowserDb: async () => {
				throw new Error("Browser DB disabled");
			},
		});

		const nativeSettings: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "native" };

		const searchRes = await tr.citeSearch(nativeSettings, "Perfusion", 10);
		expect(searchRes.ok).toBe(true);
		expect(searchRes.mode).toBe("native");
		if (searchRes.ok) {
			expect(searchRes.data.items).toEqual([
				{
					key: "SMITH2020",
					title: "Perfusion Outcomes",
					itemType: "journalArticle",
					creators: "Smith, A.",
					year: "2020",
					publication: "The Lancet",
				},
			]);
		}

		const stylesRes = await tr.citeStyles(nativeSettings);
		expect(stylesRes.ok).toBe(true);
		expect(stylesRes.mode).toBe("native");
		if (stylesRes.ok) {
			expect(stylesRes.data.styles.map((s) => s.id)).toEqual(BUILTIN_CITE_STYLES.map((s) => s.id));
		}

		const docRes = await tr.citeDocument(nativeSettings, {
			style: "apa",
			format: "html",
			wantBibliography: true,
			citations: [{ id: "c0", items: [{ key: "SMITH2020", locator: "414" }] }],
		});
		expect(docRes.ok).toBe(true);
		expect(docRes.mode).toBe("native");
		if (docRes.ok) {
			expect(docRes.data.engine).toBe("zinc-local");
			expect(docRes.data.citations).toEqual(["(Smith, 2020, p. 414)"]);
			expect(docRes.data.bibliography).toContain("Smith, A. (2020). Perfusion Outcomes.");
		}
		expect(fakeNative.calls.some((c) => c.path.startsWith("/api/items?q=Perfusion"))).toBe(true);
		expect(fakeNative.calls.some((c) => c.path === "/api/items/SMITH2020")).toBe(true);
	});

	test("cites via Web-Only Browser Library (zn-core-wasm) by falling back to /api/items + formatCitationDocumentLocal on 501", async () => {
		const fakeBrowser = makeFakeFramedPort("zinc-db", "0.5.0-wasm", ({ http, path }) => {
			if (path.startsWith("/api/cite/")) {
				return { status: 501, body: { error: "citeproc unavailable in wasm" } };
			}
			// Simulate /api/items/<key> returning 404 to also test `/api/items?limit=200` fallback!
			if (path.startsWith("/api/items/SMITH2020")) {
				return { status: 404, body: { error: "not found" } };
			}
			return mockLibraryHandler({ http, path });
		});

		const tr = new ZincTransport({
			fetch: (async () => {
				throw new Error("Desktop offline");
			}) as unknown as typeof fetch,
			connectNative: () => {
				throw new Error("Native host offline");
			},
			ensureBrowserDb: async () => {},
			connectBrowserDb: () => fakeBrowser.port,
		});

		const browserSettings: ExtensionSettings = { ...DEFAULT_SETTINGS, mode: "browser" };

		const searchRes = await tr.citeSearch(browserSettings, "smith", 20);
		expect(searchRes.ok).toBe(true);
		expect(searchRes.mode).toBe("browser");
		if (searchRes.ok) {
			expect(searchRes.data.items).toHaveLength(1);
			expect(searchRes.data.items[0]!.key).toBe("SMITH2020");
		}

		const stylesRes = await tr.citeStyles(browserSettings);
		expect(stylesRes.ok).toBe(true);
		expect(stylesRes.mode).toBe("browser");
		if (stylesRes.ok) {
			expect(stylesRes.data.styles.length).toBeGreaterThanOrEqual(7);
		}

		const docRes = await tr.citeDocument(browserSettings, {
			style: "vancouver",
			format: "html",
			wantBibliography: true,
			citations: [{ id: "c0", items: [{ key: "SMITH2020" }] }],
		});
		expect(docRes.ok).toBe(true);
		expect(docRes.mode).toBe("browser");
		if (docRes.ok) {
			expect(docRes.data.citations).toEqual(["(1)"]);
			expect(docRes.data.bibliography).toContain("1. Smith A. Perfusion Outcomes.");
		}
		expect(fakeBrowser.calls.some((c) => c.path === "/api/items?limit=200")).toBe(true);
	});

	test("uiTheme() fetches GET /api/ui/theme from Desktop and never throws when offline or in non-desktop mode", async () => {
		const mockFetch = (async (input: RequestInfo | URL) => {
			const url = String(input);
			if (url.endsWith("/api/health")) {
				return new Response(JSON.stringify({ ok: true, version: "0.5.0" }), { status: 200 });
			}
			if (url.endsWith("/api/ui/theme")) {
				return new Response(
					JSON.stringify({
						available: true,
						dark: true,
						name: "Rosé Pine",
						canvas: "#191724",
						topbar: "#1f1d2e",
						card: "#26233a",
						ink: "#e0def4",
						primary: "#c4a7e7",
						journal: "#9ccfd8",
						border: "#403d52",
					}),
					{ status: 200 },
				);
			}
			return new Response("not found", { status: 404 });
		}) as unknown as typeof fetch;

		const tr = new ZincTransport({ fetch: mockFetch });
		const res = await tr.uiTheme(DEFAULT_SETTINGS);
		expect(res.ok).toBe(true);
		expect(res.mode).toBe("desktop");
		if (res.ok) {
			expect(res.data.available).toBe(true);
			expect(res.data.dark).toBe(true);
			expect(res.data.canvas).toBe("#191724");
			expect(res.data.primary).toBe("#c4a7e7");
		}

		// Non-desktop mode returns clean { ok: false, mode }
		const browserRes = await tr.uiTheme({ ...DEFAULT_SETTINGS, mode: "browser" });
		expect(browserRes.ok).toBe(false);
		expect(browserRes.mode).toBe("browser");

		// Offline Desktop never throws
		const offlineTr = new ZincTransport({
			fetch: (async () => {
				throw new Error("ECONNREFUSED");
			}) as unknown as typeof fetch,
		});
		const offlineRes = await offlineTr.uiTheme(DEFAULT_SETTINGS);
		expect(offlineRes.ok).toBe(false);
		expect(offlineRes.mode).toBe("offline");
	});
});

describe("background.ts — zinc:gdocs:uiTheme routing", () => {
	type Listener = (
		message: unknown,
		sender: ChromeMessageSender,
		sendResponse: (response?: unknown) => void,
	) => boolean | void;

	const EXT_ID = "gdocsthemetest000000000000000000";
	let prevChrome: ChromeApi | undefined;
	let listeners: Listener[] = [];
	const origUiTheme = transport.uiTheme.bind(transport);

	beforeEach(() => {
		prevChrome = globalThis.chrome;
		listeners = [];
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
					get: async () => ({}),
					set: async () => {},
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
		transport.uiTheme = origUiTheme;
		globalThis.chrome = prevChrome;
	});

	test("routes zinc:gdocs:uiTheme to transport.uiTheme()", async () => {
		transport.uiTheme = (async () => ({
			ok: true,
			mode: "desktop",
			data: { available: true, dark: true, canvas: "#191724", card: "#26233a", ink: "#e0def4" },
		})) as typeof transport.uiTheme;

		const listener = listeners[listeners.length - 1]!;
		const resp = await new Promise<unknown>((resolvePromise) => {
			listener({ type: "zinc:gdocs:uiTheme" }, { id: EXT_ID }, resolvePromise);
		});
		expect(resp).toEqual({
			ok: true,
			mode: "desktop",
			data: { available: true, dark: true, canvas: "#191724", card: "#26233a", ink: "#e0def4" },
		});
	});
});
