// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, test } from "bun:test";
import { MAX_HTML_BYTES, capturePageSnapshot, installContentScript } from "../src/content.ts";
import type { ChromeApi } from "../src/types.ts";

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
					removeListener: () => {},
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
