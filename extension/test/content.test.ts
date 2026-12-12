// SPDX-License-Identifier: Apache-2.0

import { afterEach, describe, expect, test } from "bun:test";
import {
	MAX_HTML_BYTES,
	MAX_PDF_BYTES,
	capturePageSnapshot,
	detectPdf,
	fetchPdfBytesInPage,
	installContentScript,
} from "../src/content.ts";
import type { ChromeApi } from "../src/types.ts";
import { parseHtml } from "./mini_dom.ts";

interface FakeElement {
	tagName: string;
	attrs: Record<string, string>;
	textContent: string;
	innerHTML: string;
	outerHTML: string;
	content?: string;
	getAttribute(name: string): string | null;
}

function makeEl(
	tagName: string,
	attrs: Record<string, string> = {},
	innerHTML = "",
	textContent = innerHTML,
): FakeElement {
	const attrStr = Object.entries(attrs)
		.map(([k, v]) => ` ${k}="${v}"`)
		.join("");
	const upper = tagName.toUpperCase();
	const outerHTML =
		upper === "META" || upper === "LINK" || upper === "BASE" || upper === "EMBED"
			? `<${tagName.toLowerCase()}${attrStr}>`
			: `<${tagName.toLowerCase()}${attrStr}>${innerHTML}</${tagName.toLowerCase()}>`;
	return {
		tagName: upper,
		attrs,
		textContent,
		innerHTML,
		outerHTML,
		content: attrs.content,
		getAttribute(name: string) {
			const lower = name.toLowerCase();
			for (const [k, v] of Object.entries(attrs)) {
				if (k.toLowerCase() === lower) return v;
			}
			return null;
		},
	};
}

interface FakeDocOptions {
	url?: string;
	title?: string;
	contentType?: string;
	selection?: string;
	headChildren?: FakeElement[];
	bodyChildren?: FakeElement[];
	mainHtml?: string;
	articleHtml?: string;
	bodyInnerHtml?: string;
	fullOuterHtml?: string;
	noDocumentElement?: boolean;
}

function makeFakeEnv(opts: FakeDocOptions): { doc: Document; win: Window } {
	const url = opts.url ?? "https://journal.example/articles/123";
	const headChildren = opts.headChildren ?? [];
	const bodyChildren = opts.bodyChildren ?? [];
	const allElements = [...headChildren, ...bodyChildren];

	const matchesSelector = (el: FakeElement, selector: string): boolean => {
		const s = selector.trim();
		if (s === 'embed[type="application/pdf"]') {
			return el.tagName === "EMBED" && el.getAttribute("type") === "application/pdf";
		}
		if (s === 'link[rel="canonical" i]') {
			return el.tagName === "LINK" && el.getAttribute("rel")?.toLowerCase() === "canonical";
		}
		if (s === 'meta[property="og:url" i]') {
			return el.tagName === "META" && el.getAttribute("property")?.toLowerCase() === "og:url";
		}
		if (s === 'meta[name="citation_title" i]') {
			return el.tagName === "META" && el.getAttribute("name")?.toLowerCase() === "citation_title";
		}
		if (s === 'meta[property="og:title" i]') {
			return el.tagName === "META" && el.getAttribute("property")?.toLowerCase() === "og:title";
		}
		if (s === 'meta[name="citation_pdf_url" i]') {
			return el.tagName === "META" && el.getAttribute("name")?.toLowerCase() === "citation_pdf_url";
		}
		if (s === 'meta[name="eprints.document_url" i]') {
			return el.tagName === "META" && el.getAttribute("name")?.toLowerCase() === "eprints.document_url";
		}
		if (s === 'meta[name="wkhealth_pdf_url" i]') {
			return el.tagName === "META" && el.getAttribute("name")?.toLowerCase() === "wkhealth_pdf_url";
		}
		if (s === 'meta[name="bepress_citation_pdf_url" i]') {
			return (
				el.tagName === "META" &&
				el.getAttribute("name")?.toLowerCase() === "bepress_citation_pdf_url"
			);
		}
		if (s.includes("data-track-action")) {
			// Attribute-cue selector list: any anchor carrying a PDF cue attribute.
			return (
				el.tagName === "A" &&
				el.getAttribute("href") !== null &&
				[
					["data-track-action", /pdf/i],
					["data-test", /pdf/i],
					["aria-label", /download pdf/i],
					["title", /pdf/i],
				].some(([name, re]) => (re as RegExp).test(el.getAttribute(name as string) ?? ""))
			);
		}
		if (s === 'link[rel="alternate" i][type="application/pdf" i]') {
			return (
				el.tagName === "LINK" &&
				el.getAttribute("rel")?.toLowerCase() === "alternate" &&
				el.getAttribute("type")?.toLowerCase() === "application/pdf"
			);
		}
		if (s === "a[href]") {
			return el.tagName === "A" && el.getAttribute("href") !== null;
		}
		if (s === "h1") {
			return el.tagName === "H1";
		}
		if (s === 'script[type="application/ld+json" i]') {
			return (
				el.tagName === "SCRIPT" &&
				el.getAttribute("type")?.toLowerCase() === "application/ld+json"
			);
		}
		if (s === "span.Z3988[title]") {
			return (
				el.tagName === "SPAN" &&
				(el.getAttribute("class") ?? "").split(/\s+/).includes("Z3988") &&
				el.getAttribute("title") !== null
			);
		}
		return false;
	};

	const headInnerHtml = headChildren.map((c) => c.outerHTML).join("\n");
	const bodyInnerHtml =
		opts.bodyInnerHtml ??
		(bodyChildren.map((c) => c.outerHTML).join("\n") + (opts.mainHtml ?? opts.articleHtml ?? ""));
	const fullOuterHtml =
		opts.fullOuterHtml ?? `<html><head>${headInnerHtml}</head><body>${bodyInnerHtml}</body></html>`;

	const fakeBody = {
		innerHTML: bodyInnerHtml,
		querySelectorAll(selector: string) {
			return bodyChildren.filter((el) => matchesSelector(el, selector));
		},
	};

	const fakeHead = {
		innerHTML: headInnerHtml,
		children: headChildren,
	};

	const fakeDoc = {
		title: opts.title ?? "",
		contentType: opts.contentType ?? "text/html",
		head: fakeHead,
		body: fakeBody,
		documentElement: opts.noDocumentElement ? null : { outerHTML: fullOuterHtml },
		querySelector(selector: string) {
			if (selector === "main") {
				return opts.mainHtml !== undefined ? { innerHTML: opts.mainHtml } : null;
			}
			if (selector === "article") {
				return opts.articleHtml !== undefined ? { innerHTML: opts.articleHtml } : null;
			}
			return allElements.find((el) => matchesSelector(el, selector)) ?? null;
		},
		querySelectorAll(selector: string) {
			return allElements.filter((el) => matchesSelector(el, selector));
		},
	} as unknown as Document;

	const fakeWin = {
		location: { href: url },
		getSelection: () => (opts.selection !== undefined ? { toString: () => opts.selection! } : null),
	} as unknown as Window;

	return { doc: fakeDoc, win: fakeWin };
}

const originalChrome = globalThis.chrome;
const originalDocument = globalThis.document;
const originalWindow = globalThis.window;

afterEach(() => {
	globalThis.chrome = originalChrome;
	(globalThis as Record<string, unknown>).document = originalDocument;
	(globalThis as Record<string, unknown>).window = originalWindow;
	delete (globalThis as Record<string, unknown>).__ZINC_CONTENT_SCRIPT_INSTALLED__;
});

describe("capturePageSnapshot — metadata, canonical URL, title fallbacks, and PDF detection", () => {
	test("captures webpage HTML, canonical URL, trimmed selection, and omits identical canonical", () => {
		const { doc, win } = makeFakeEnv({
			url: "https://journal.example/paper?utm_source=feed",
			title: "  Quiet Paper Outcomes  ",
			selection: "  key clinical finding  ",
			headChildren: [
				makeEl("link", { rel: "canonical", href: "/paper" }),
				makeEl("title", {}, "Quiet Paper Outcomes"),
			],
		});

		const snap = capturePageSnapshot(doc, win);
		expect(snap.url).toBe("https://journal.example/paper?utm_source=feed");
		expect(snap.canonicalUrl).toBe("https://journal.example/paper");
		expect(snap.title).toBe("Quiet Paper Outcomes");
		expect(snap.selection).toBe("key clinical finding");
		expect(snap.isPdf).toBe(false);
		expect(snap.html).toStartWith("<!DOCTYPE html>\n<html>");

		// When canonical matches current URL, canonicalUrl is omitted
		const same = makeFakeEnv({
			url: "https://journal.example/paper",
			title: "Paper",
			headChildren: [makeEl("link", { rel: "canonical", href: "https://journal.example/paper" })],
		});
		expect(capturePageSnapshot(same.doc, same.win).canonicalUrl).toBeUndefined();

		// Falls back to og:url and rejects non-http(s) canonical URLs
		const og = makeFakeEnv({
			url: "https://journal.example/p/1",
			title: "Paper",
			headChildren: [makeEl("meta", { property: "og:url", content: "https://journal.example/canonical/1" })],
		});
		expect(capturePageSnapshot(og.doc, og.win).canonicalUrl).toBe("https://journal.example/canonical/1");

		const badCanonical = makeFakeEnv({
			url: "https://journal.example/p/1",
			title: "Paper",
			headChildren: [makeEl("link", { rel: "canonical", href: "javascript:alert(1)" })],
		});
		expect(capturePageSnapshot(badCanonical.doc, badCanonical.win).canonicalUrl).toBeUndefined();
	});

	test("follows title fallback chain: document.title -> citation_title -> og:title -> h1 -> url", () => {
		const citation = makeFakeEnv({
			url: "https://journal.example/a",
			headChildren: [
				makeEl("meta", { name: "citation_title", content: "Citation Title" }),
				makeEl("meta", { property: "og:title", content: "OG Title" }),
			],
			bodyChildren: [makeEl("h1", {}, "Heading Title")],
		});
		expect(capturePageSnapshot(citation.doc, citation.win).title).toBe("Citation Title");

		const ogOnly = makeFakeEnv({
			url: "https://journal.example/b",
			headChildren: [makeEl("meta", { property: "og:title", content: "OG Title" })],
			bodyChildren: [makeEl("h1", {}, "Heading Title")],
		});
		expect(capturePageSnapshot(ogOnly.doc, ogOnly.win).title).toBe("OG Title");

		const h1Only = makeFakeEnv({
			url: "https://journal.example/c",
			bodyChildren: [makeEl("h1", {}, "  Heading Title  ")],
		});
		expect(capturePageSnapshot(h1Only.doc, h1Only.win).title).toBe("Heading Title");

		const urlFallback = makeFakeEnv({
			url: "https://journal.example/d",
		});
		expect(capturePageSnapshot(urlFallback.doc, urlFallback.win).title).toBe(
			"https://journal.example/d",
		);
	});

	test("detects direct PDF views (contentType, embed, .pdf URL) and omits HTML payload", () => {
		const byContentType = makeFakeEnv({
			url: "https://arxiv.org/pdf/2501.00001",
			contentType: "application/pdf",
		});
		const s1 = capturePageSnapshot(byContentType.doc, byContentType.win);
		expect(s1.isPdf).toBe(true);
		expect(s1.pdfUrl).toBe("https://arxiv.org/pdf/2501.00001");
		expect(s1.html).toBeUndefined();

		const byEmbed = makeFakeEnv({
			url: "https://viewer.example/open?id=7",
			bodyChildren: [makeEl("embed", { type: "application/pdf", src: "/files/paper.pdf" })],
		});
		const s2 = capturePageSnapshot(byEmbed.doc, byEmbed.win);
		expect(s2.isPdf).toBe(true);
		expect(s2.pdfUrl).toBe("https://viewer.example/files/paper.pdf");
		expect(s2.html).toBeUndefined();

		// about:blank embed src falls back to tab URL
		const byBlankEmbed = makeFakeEnv({
			url: "https://viewer.example/doc",
			bodyChildren: [makeEl("embed", { type: "application/pdf", src: "about:blank" })],
		});
		expect(capturePageSnapshot(byBlankEmbed.doc, byBlankEmbed.win).pdfUrl).toBe(
			"https://viewer.example/doc",
		);

		const byUrlExt = makeFakeEnv({
			url: "https://cdn.example/files/study.PDF?download=1#page=2",
		});
		const s3 = capturePageSnapshot(byUrlExt.doc, byUrlExt.win);
		expect(s3.isPdf).toBe(true);
		expect(s3.pdfUrl).toBe("https://cdn.example/files/study.PDF?download=1#page=2");
		expect(s3.html).toBeUndefined();
	});

	test("discovers scholarly PDF links from meta tags, alternate link, and anchor fallback", () => {
		const metaCitation = makeFakeEnv({
			url: "https://journal.example/art/1",
			headChildren: [makeEl("meta", { name: "citation_pdf_url", content: "/art/1.pdf" })],
		});
		const s1 = capturePageSnapshot(metaCitation.doc, metaCitation.win);
		expect(s1.isPdf).toBe(false);
		expect(s1.pdfUrl).toBe("https://journal.example/art/1.pdf");

		const eprints = makeFakeEnv({
			url: "https://repo.example/id/42",
			headChildren: [makeEl("meta", { name: "eprints.document_url", content: "https://repo.example/42.pdf" })],
		});
		expect(capturePageSnapshot(eprints.doc, eprints.win).pdfUrl).toBe("https://repo.example/42.pdf");

		const altLink = makeFakeEnv({
			url: "https://journal.example/art/2",
			headChildren: [
				makeEl("link", { rel: "alternate", type: "application/pdf", href: "/art/2/fulltext" }),
			],
		});
		expect(capturePageSnapshot(altLink.doc, altLink.win).pdfUrl).toBe(
			"https://journal.example/art/2/fulltext",
		);

		const anchorFallback = makeFakeEnv({
			url: "https://journal.example/art/3",
			bodyChildren: [
				makeEl("a", { href: "javascript:void(0)" }, "Ignore"),
				makeEl("a", { href: "/downloads/manuscript.pdf" }, "Download PDF"),
			],
		});
		expect(capturePageSnapshot(anchorFallback.doc, anchorFallback.win).pdfUrl).toBe(
			"https://journal.example/downloads/manuscript.pdf",
		);
	});

	test("truncates oversized (> 2 MiB) HTML safely while preserving metadata, JSON-LD, COinS, and UTF-16 surrogates", () => {
		// Bloated <head> (> 512 KiB) with giant inline <style> + scholarly <meta> + JSON-LD
		const giantStyle = makeEl("style", {}, "body{color:red;}".repeat(40_000));
		const metaDoi = makeEl("meta", { name: "citation_doi", content: "10.1000/big-paper" });
		const headJsonLd = makeEl(
			"script",
			{ type: "application/ld+json" },
			'{"@type":"ScholarlyArticle","name":"Big Paper"}',
		);
		const ignoredScript = makeEl("script", { type: "text/javascript" }, "var x = 1;".repeat(20_000));

		// Body metadata snippets + huge multi-byte emoji payload exceeding 2 MiB
		const bodyJsonLd = makeEl(
			"script",
			{ type: "application/ld+json" },
			'{"@type":"Dataset","identifier":"ds-42"}',
		);
		const coinsSpan = makeEl("span", {
			class: "Z3988",
			title: "ctx_ver=Z39.88-2004&rft.atitle=Big+Paper",
		});
		// 4-byte UTF-8 / UTF-16 surrogate pair emoji repeated to force truncation right across a boundary
		const hugeMain = `<p>${"🧪".repeat(600_000)}</p>`;
		const hugeFull = `<html><head>${giantStyle.outerHTML}</head><body>${hugeMain}</body></html>`;

		const { doc, win } = makeFakeEnv({
			url: "https://journal.example/huge",
			title: "Big Paper",
			headChildren: [makeEl("title", {}, "Big Paper"), metaDoi, headJsonLd, giantStyle, ignoredScript],
			bodyChildren: [bodyJsonLd, coinsSpan],
			mainHtml: hugeMain,
			fullOuterHtml: hugeFull,
		});

		const snap = capturePageSnapshot(doc, win);
		expect(snap.html).toBeDefined();
		const bytes = new TextEncoder().encode(snap.html!).byteLength;
		expect(bytes).toBeLessThanOrEqual(MAX_HTML_BYTES);

		// Scholarly metadata preserved even after compaction
		expect(snap.html).toContain('name="citation_doi"');
		expect(snap.html).toContain('"ScholarlyArticle"');
		expect(snap.html).toContain('"Dataset"');
		expect(snap.html).toContain("ctx_ver=Z39.88-2004");
		// Bloated inline CSS and non-JSON script dropped from compact head
		expect(snap.html).not.toContain("var x = 1;");

		// No lone UTF-16 surrogates created by truncation
		const str = snap.html!;
		let hasLoneSurrogate = false;
		for (let i = 0; i < str.length; i++) {
			const code = str.charCodeAt(i);
			if (code >= 0xd800 && code <= 0xdbff) {
				const next = str.charCodeAt(i + 1);
				if (!(next >= 0xdc00 && next <= 0xdfff)) {
					hasLoneSurrogate = true;
					break;
				}
				i++;
			} else if (code >= 0xdc00 && code <= 0xdfff) {
				hasLoneSurrogate = true;
				break;
			}
		}
		expect(hasLoneSurrogate).toBe(false);
	});

	test("returns undefined html when documentElement is null", () => {
		const { doc, win } = makeFakeEnv({
			url: "https://example.org/empty",
			title: "Empty",
			noDocumentElement: true,
		});
		const snap = capturePageSnapshot(doc, win);
		expect(snap.html).toBeUndefined();
		expect(snap.title).toBe("Empty");
	});
});

function detect(url: string, children: { head?: FakeElement[]; body?: FakeElement[] } = {}) {
	const { doc } = makeFakeEnv({
		url,
		headChildren: children.head ?? [],
		bodyChildren: children.body ?? [],
	});
	return detectPdf(doc, url);
}

describe("detectPdf — in-page PDF link discovery", () => {
	test("reads bepress_citation_pdf_url metadata", () => {
		expect(
			detect("https://repo.example/item/1", {
				head: [makeEl("meta", { name: "bepress_citation_pdf_url", content: "/viewcontent.cgi?a=1" })],
			}),
		).toEqual({ isPdf: false, pdfUrl: "https://repo.example/viewcontent.cgi?a=1" });
	});

	test("maps arXiv abstract pages to the PDF URL, including old-style IDs and trailing slashes", () => {
		expect(detect("https://arxiv.org/abs/2101.00001v2").pdfUrl).toBe(
			"https://arxiv.org/pdf/2101.00001v2.pdf",
		);
		expect(detect("https://arxiv.org/abs/hep-th/9901001/").pdfUrl).toBe(
			"https://arxiv.org/pdf/hep-th/9901001.pdf",
		);
		expect(detect("https://arxiv.org/list/cs.AI/recent").pdfUrl).toBeUndefined();
	});

	test("maps bioRxiv / medRxiv content pages to .full.pdf, stripping .full / .abstract / trailing slash", () => {
		const expected = "https://www.biorxiv.org/content/10.1101/2020.01.01.123456v1.full.pdf";
		for (const suffix of ["", ".full", ".abstract", "/", ".full/"]) {
			expect(detect(`https://www.biorxiv.org/content/10.1101/2020.01.01.123456v1${suffix}`).pdfUrl).toBe(
				expected,
			);
		}
		expect(detect("https://www.medrxiv.org/content/10.1101/2021.02.03.21251234v2.full").pdfUrl).toBe(
			"https://www.medrxiv.org/content/10.1101/2021.02.03.21251234v2.full.pdf",
		);
		expect(detect("https://www.biorxiv.org/about").pdfUrl).toBeUndefined();
	});

	test("citation_pdf_url metadata wins over the preprint URL rewrite", () => {
		expect(
			detect("https://arxiv.org/abs/2101.00001", {
				head: [makeEl("meta", { name: "citation_pdf_url", content: "https://arxiv.org/pdf/2101.00001v9" })],
			}).pdfUrl,
		).toBe("https://arxiv.org/pdf/2101.00001v9");
	});

	test.each([
		["/pdf/10.1021/acs.1", "https://journal.example/pdf/10.1021/acs.1"],
		["/doi/pdfdirect/10.1002/abc", "https://journal.example/doi/pdfdirect/10.1002/abc"],
		["/pdfs/2020/paper", "https://journal.example/pdfs/2020/paper"],
		["/action/showPdf?pii=S0140", "https://journal.example/action/showPdf?pii=S0140"],
		["/get?id=7&download=pdf", "https://journal.example/get?id=7&download=pdf"],
		["/get?id=7&type=pdf", "https://journal.example/get?id=7&type=pdf"],
	])("finds the publisher PDF anchor %s", (href: string, expected: string) => {
		const result = detect("https://journal.example/article/1", {
			body: [makeEl("a", { href: "/about" }, "About"), makeEl("a", { href }, "PDF")],
		});
		expect(result).toEqual({ isPdf: false, pdfUrl: expected });
	});

	test("falls back to anchors with PDF cue attributes and skips self-links", () => {
		const url = "https://journal.example/article/1";
		expect(
			detect(url, {
				body: [makeEl("a", { href: "/dl/77", "data-track-action": "download pdf" }, "Get")],
			}).pdfUrl,
		).toBe("https://journal.example/dl/77");
		expect(
			detect(url, { body: [makeEl("a", { href: "/dl/78", "data-test": "pdf-link" }, "Get")] }).pdfUrl,
		).toBe("https://journal.example/dl/78");
		expect(
			detect(url, {
				body: [makeEl("a", { href: "/dl/79", "aria-label": "Download PDF" }, "Get")],
			}).pdfUrl,
		).toBe("https://journal.example/dl/79");
		expect(
			detect(url, { body: [makeEl("a", { href: "/dl/80", title: "View PDF" }, "Get")] }).pdfUrl,
		).toBe("https://journal.example/dl/80");

		// `href="#"` and the page's own URL are not PDFs.
		expect(
			detect(url, {
				body: [
					makeEl("a", { href: "#", "data-track-action": "pdf" }, "Self"),
					makeEl("a", { href: `${url}#top`, title: "PDF help" }, "Self"),
				],
			}),
		).toEqual({ isPdf: false });
	});

	test("ignores non-PDF anchors", () => {
		expect(
			detect("https://journal.example/article/1", {
				body: [
					makeEl("a", { href: "/article/2" }, "Next"),
					makeEl("a", { href: "/pdfx/readme" }, "Readme"),
					makeEl("a", { href: "mailto:a@b.example?subject=pdf" }, "Mail"),
				],
			}),
		).toEqual({ isPdf: false });
	});
});

function pdfBytes(extra = 64): Uint8Array {
	const body = new Uint8Array(5 + extra);
	body.set([0x25, 0x50, 0x44, 0x46, 0x2d]);
	for (let i = 5; i < body.length; i++) body[i] = i % 251;
	return body;
}

describe("fetchPdfBytesInPage", () => {
	const originalFetch = globalThis.fetch;
	afterEach(() => {
		globalThis.fetch = originalFetch;
	});

	function mockFetch(response: Response, seen?: Array<{ url: string; init?: RequestInit }>): void {
		globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
			seen?.push({ url: String(input), init });
			return response;
		}) as typeof fetch;
	}

	test("downloads with page credentials and returns base64, filename, and byte length", async () => {
		const bytes = pdfBytes();
		const seen: Array<{ url: string; init?: RequestInit }> = [];
		mockFetch(
			new Response(bytes, {
				status: 200,
				headers: { "Content-Disposition": 'attachment; filename="Smith 2020.pdf"' },
			}),
			seen,
		);
		const res = await fetchPdfBytesInPage("https://publisher.example/files/x");
		expect(res.ok).toBe(true);
		if (!res.ok) return;
		expect(res.filename).toBe("Smith 2020.pdf");
		expect(res.byteLength).toBe(bytes.byteLength);
		expect(Buffer.from(res.dataBase64, "base64").equals(Buffer.from(bytes))).toBe(true);
		expect(seen[0]?.url).toBe("https://publisher.example/files/x");
		expect(seen[0]?.init?.credentials).toBe("include");
		expect(seen[0]?.init?.headers).toEqual({ Accept: "application/pdf, */*;q=0.5" });
	});

	test("base64-encodes multi-megabyte PDFs without overflowing the stack or corrupting chunk seams", async () => {
		const bytes = pdfBytes(3 * 1024 * 1024 + 1);
		mockFetch(new Response(bytes, { status: 200 }));
		const res = await fetchPdfBytesInPage("https://publisher.example/big.pdf");
		expect(res.ok).toBe(true);
		if (!res.ok) return;
		expect(res.byteLength).toBe(bytes.byteLength);
		expect(Buffer.from(res.dataBase64, "base64").equals(Buffer.from(bytes))).toBe(true);
	});

	test("derives the filename from Content-Disposition filename*, then the URL path, then a default", async () => {
		mockFetch(
			new Response(pdfBytes(), {
				headers: { "Content-Disposition": "attachment; filename*=UTF-8''Caf%C3%A9%20paper" },
			}),
		);
		const star = await fetchPdfBytesInPage("https://publisher.example/x");
		expect(star.ok && star.filename).toBe("Café paper.pdf");

		mockFetch(new Response(pdfBytes()));
		const fromUrl = await fetchPdfBytesInPage("https://publisher.example/files/My%20Paper.PDF?x=1");
		expect(fromUrl.ok && fromUrl.filename).toBe("My Paper.PDF");

		mockFetch(new Response(pdfBytes()));
		const noSuffix = await fetchPdfBytesInPage("https://publisher.example/download/12345");
		expect(noSuffix.ok && noSuffix.filename).toBe("12345.pdf");

		mockFetch(new Response(pdfBytes()));
		const fallback = await fetchPdfBytesInPage("https://publisher.example/");
		expect(fallback.ok && fallback.filename).toBe("document.pdf");

		mockFetch(
			new Response(pdfBytes(), {
				headers: { "Content-Disposition": 'attachment; filename="../../etc/passwd"' },
			}),
		);
		const traversal = await fetchPdfBytesInPage("https://publisher.example/x");
		expect(traversal.ok && traversal.filename).toBe("passwd.pdf");
	});

	test("rejects non-http(s) and malformed URLs without fetching", async () => {
		let called = false;
		globalThis.fetch = (async () => {
			called = true;
			return new Response(pdfBytes());
		}) as unknown as typeof fetch;
		for (const bad of ["file:///etc/passwd", "ftp://host/x.pdf", "javascript:alert(1)", "not a url", ""]) {
			expect((await fetchPdfBytesInPage(bad)).ok).toBe(false);
		}
		expect(called).toBe(false);
	});

	test("rejects non-2xx responses", async () => {
		mockFetch(new Response("denied", { status: 403 }));
		expect(await fetchPdfBytesInPage("https://publisher.example/x.pdf")).toEqual({
			ok: false,
			error: "PDF download failed (HTTP 403)",
		});
	});

	test("rejects bodies that do not start with %PDF-", async () => {
		mockFetch(new Response("<html><body>Sign in</body></html>", { status: 200 }));
		const html = await fetchPdfBytesInPage("https://publisher.example/x.pdf");
		expect(html).toEqual({ ok: false, error: "The downloaded file is not a PDF" });

		mockFetch(new Response(new Uint8Array([0x25, 0x50, 0x44]), { status: 200 }));
		expect((await fetchPdfBytesInPage("https://publisher.example/x.pdf")).ok).toBe(false);
	});

	test("enforces the 50 MiB cap from Content-Length and while streaming", async () => {
		expect(MAX_PDF_BYTES).toBe(50 * 1024 * 1024);

		mockFetch(
			new Response(pdfBytes(), {
				headers: { "Content-Length": String(MAX_PDF_BYTES + 1) },
			}),
		);
		const declared = await fetchPdfBytesInPage("https://publisher.example/x.pdf");
		expect(declared.ok).toBe(false);
		expect(!declared.ok && declared.error).toContain("50 MiB");

		// No Content-Length: the stream itself is cut off once it passes the cap.
		let pulled = 0;
		const stream = new ReadableStream<Uint8Array>({
			pull(controller) {
				const chunk = new Uint8Array(8 * 1024 * 1024);
				if (pulled === 0) chunk.set([0x25, 0x50, 0x44, 0x46, 0x2d]);
				pulled += chunk.byteLength;
				controller.enqueue(chunk);
			},
		});
		mockFetch(new Response(stream, { status: 200 }));
		const streamed = await fetchPdfBytesInPage("https://publisher.example/x.pdf");
		expect(streamed.ok).toBe(false);
		expect(!streamed.ok && streamed.error).toContain("50 MiB");
		expect(pulled).toBeLessThan(MAX_PDF_BYTES + 32 * 1024 * 1024);
	});

	test("reports network failures as errors instead of throwing", async () => {
		globalThis.fetch = (async () => {
			throw new TypeError("Failed to fetch");
		}) as unknown as typeof fetch;
		const res = await fetchPdfBytesInPage("https://publisher.example/x.pdf");
		expect(res.ok).toBe(false);
		expect(!res.ok && res.error).toContain("Failed to fetch");
	});
});

describe("installContentScript — zinc:fetchPdfBytes", () => {
	const originalFetch = globalThis.fetch;
	afterEach(() => {
		globalThis.fetch = originalFetch;
	});

	test("answers asynchronously and keeps the message channel open", async () => {
		const listeners: Array<
			(msg: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => boolean | void
		> = [];
		globalThis.chrome = {
			runtime: {
				id: "ext-id",
				onMessage: { addListener: (cb) => listeners.push(cb), removeListener: () => { } },
			},
		} as unknown as ChromeApi;
		globalThis.fetch = (async () =>
			new Response(pdfBytes(), { status: 200 })) as unknown as typeof fetch;

		installContentScript();
		// The extension tsconfig targets ES2022, which lacks `Promise.withResolvers`.
		const goodReply = new Promise<unknown>((resolve) => {
			const keepOpen = listeners[0]!(
				{ type: "zinc:fetchPdfBytes", pdfUrl: "https://publisher.example/p.pdf" },
				{},
				resolve,
			);
			expect(keepOpen).toBe(true);
		});
		expect(await goodReply).toMatchObject({ ok: true, filename: "p.pdf", byteLength: 69 });

		const badReply = new Promise<unknown>((resolve) => {
			listeners[0]!({ type: "zinc:fetchPdfBytes" }, {}, resolve);
		});
		expect(await badReply).toMatchObject({ ok: false });
	});
});

describe("installContentScript — message handler wiring", () => {
	test("handles zinc:capturePage, ignores unknown messages, and installs idempotently", () => {
		const listeners: Array<
			(msg: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => boolean | void
		> = [];
		globalThis.chrome = {
			runtime: {
				id: "ext-id",
				onMessage: {
					addListener: (cb) => listeners.push(cb),
					removeListener: () => { },
				},
			},
		} as unknown as ChromeApi;

		const { doc, win } = makeFakeEnv({
			url: "https://example.org/article",
			title: "Article Title",
		});
		(globalThis as Record<string, unknown>).document = doc;
		(globalThis as Record<string, unknown>).window = win;

		installContentScript();
		installContentScript(); // idempotent second call
		expect(listeners).toHaveLength(1);

		const listener = listeners[0]!;
		let reply: unknown;
		const keepOpen = listener({ type: "zinc:capturePage" }, {}, (r) => {
			reply = r;
		});
		expect(keepOpen).toBe(false);
		expect(reply).toMatchObject({
			ok: true,
			page: {
				url: "https://example.org/article",
				title: "Article Title",
				isPdf: false,
			},
		});

		// Unknown and non-object messages are ignored
		let ignoredReply: unknown = "untouched";
		expect(listener(null, {}, (r) => { ignoredReply = r; })).toBe(false);
		expect(listener({ type: "unknown:msg" }, {}, (r) => { ignoredReply = r; })).toBe(false);
		expect(ignoredReply).toBe("untouched");
	});
});

describe("installContentScript — zinc:extractSearchResults", () => {
	test("extracts the result rows of the current search page synchronously", () => {
		const listeners: Array<
			(msg: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => boolean | void
		> = [];
		globalThis.chrome = {
			runtime: {
				id: "ext-id",
				onMessage: { addListener: (cb) => listeners.push(cb), removeListener: () => { } },
			},
		} as unknown as ChromeApi;
		(globalThis as Record<string, unknown>).document = parseHtml(
			`<article class="full-docsum"><a class="docsum-title" href="/32940301/">Array programming with NumPy.</a></article>`,
		);
		(globalThis as Record<string, unknown>).window = {
			location: { href: "https://pubmed.ncbi.nlm.nih.gov/?term=numpy" },
		};

		installContentScript();
		let reply: unknown;
		const keepOpen = listeners[0]!({ type: "zinc:extractSearchResults" }, {}, (r) => {
			reply = r;
		});
		expect(keepOpen).toBe(false);
		expect(reply).toEqual({
			ok: true,
			items: [
				{
					id: "r1",
					title: "Array programming with NumPy.",
					url: "https://pubmed.ncbi.nlm.nih.gov/32940301/",
					identifier: "PMID:32940301",
					itemType: "journalArticle",
				},
			],
		});
	});
});
