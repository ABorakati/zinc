// SPDX-License-Identifier: Apache-2.0

import { describe, expect, test } from "bun:test";
import {
	detectPageItemType,
	iconKeyForItemType,
	installPageDetector,
	labelForItemType,
} from "../src/detect.ts";

interface FakeNode {
	attrs: Record<string, string>;
	textContent: string;
	getAttribute(name: string): string | null;
}

function el(attrs: Record<string, string> = {}, textContent = ""): FakeNode {
	return {
		attrs,
		textContent,
		getAttribute(name: string) {
			const lower = name.toLowerCase();
			for (const [k, v] of Object.entries(attrs)) {
				if (k.toLowerCase() === lower) return v;
			}
			return null;
		},
	};
}

interface MockDocSpec {
	contentType?: string;
	metas?: Array<Record<string, string>>;
	links?: Array<Record<string, string>>;
	jsonLd?: string[];
	anchors?: Array<Record<string, string>>;
	hasPdfEmbed?: boolean;
	selectorCounts?: Record<string, number>;
}

function makeDoc(spec: MockDocSpec = {}): Document {
	const metas = (spec.metas ?? []).map((a) => el(a));
	const links = (spec.links ?? []).map((a) => el(a));
	const jsonLdNodes = (spec.jsonLd ?? []).map((txt) => el({ type: "application/ld+json" }, txt));
	const anchorNodes = (spec.anchors ?? []).map((a) => el(a));

	const matchAttr = (node: FakeNode, selector: string): boolean => {
		const attrMatches = [...selector.matchAll(/\[([^\]=^]+)(?:(\^?=)"([^"]+)"(?:\s+i)?)?\]/g)];
		for (const m of attrMatches) {
			const attrName = m[1]!.trim();
			const op = m[2];
			const expected = m[3];
			const actual = node.getAttribute(attrName);
			if (actual === null) return false;
			if (op === "=" && expected !== undefined) {
				if (actual.toLowerCase() !== expected.toLowerCase()) return false;
			} else if (op === "^=" && expected !== undefined) {
				if (!actual.toLowerCase().startsWith(expected.toLowerCase())) return false;
			}
		}
		return attrMatches.length > 0;
	};

	const queryAll = (selector: string): FakeNode[] => {
		const trimmed = selector.trim();
		if (spec.selectorCounts && trimmed in spec.selectorCounts) {
			return Array.from({ length: spec.selectorCounts[trimmed]! }, () => el());
		}
		if (trimmed.startsWith("embed[") && spec.hasPdfEmbed) {
			return [el({ type: "application/pdf" })];
		}
		if (trimmed.startsWith("meta[")) {
			return metas.filter((m) => matchAttr(m, trimmed));
		}
		if (trimmed.startsWith("link[")) {
			return links.filter((l) => matchAttr(l, trimmed));
		}
		if (trimmed.startsWith("script[")) {
			return jsonLdNodes;
		}
		if (trimmed === "a[href]") {
			return anchorNodes.filter((a) => a.getAttribute("href") !== null);
		}
		if (trimmed.includes("data-track-action")) {
			// Attribute-cue selector list: any anchor carrying a PDF cue attribute.
			return anchorNodes.filter(
				(a) =>
					a.getAttribute("href") !== null &&
					["data-track-action", "data-test", "aria-label"].some((name) =>
						/pdf/i.test(a.getAttribute(name) ?? ""),
					),
			);
		}
		return [];
	};

	return {
		contentType: spec.contentType ?? "text/html",
		querySelector(selector: string) {
			return queryAll(selector)[0] ?? null;
		},
		querySelectorAll(selector: string) {
			return queryAll(selector);
		},
	} as unknown as Document;
}

describe("detectPageItemType — dynamic toolbar icon classification", () => {
	test("identifies The Lancet journal articles with PDF hint", () => {
		const url =
			"https://www.thelancet.com/journals/lancet/article/PIIS0140-6736(25)00001-X/fulltext";
		const lancet = makeDoc({
			metas: [
				{ name: "citation_title", content: "Liver transplantation outcomes" },
				{ name: "citation_journal_title", content: "The Lancet" },
				{ name: "citation_doi", content: "10.1016/S0140-6736(25)00001-X" },
				{ name: "citation_pdf_url", content: "https://www.thelancet.com/action/showPdf?pii=1" },
			],
		});
		expect(detectPageItemType(lancet, url)).toEqual({
			itemType: "journalArticle",
			iconKey: "article",
			label: "Journal Article",
			isPdf: false,
			hasPdf: true,
			doi: "10.1016/S0140-6736(25)00001-X",
		});
	});

	test("identifies arXiv abstracts as preprints and arXiv search/list as multiple items", () => {
		const abs = makeDoc({
			metas: [
				{ name: "citation_arxiv_id", content: "2601.12345" },
				{ name: "citation_pdf_url", content: "https://arxiv.org/pdf/2601.12345.pdf" },
			],
		});
		expect(detectPageItemType(abs, "https://arxiv.org/abs/2601.12345")).toEqual({
			itemType: "preprint",
			iconKey: "preprint",
			label: "Preprint",
			isPdf: false,
			hasPdf: true,
			arxivId: "2601.12345",
		});

		expect(
			detectPageItemType(makeDoc(), "https://arxiv.org/list/cs.AI/recent").iconKey,
		).toBe("multiple");
	});

	test("identifies Google Scholar and PubMed search results as multiple (folder icon) and single PubMed as journalArticle", () => {
		const scholar = makeDoc({ selectorCounts: { ".gs_r.gs_or": 5 } });
		expect(
			detectPageItemType(scholar, "https://scholar.google.com/scholar?q=liver+transplantation"),
		).toMatchObject({
			itemType: "multiple",
			iconKey: "multiple",
			label: "Multiple Items",
		});

		const pubmedSearch = makeDoc({
			selectorCounts: { ".docsum-wrap, article.full-docsum": 4 },
		});
		expect(
			detectPageItemType(pubmedSearch, "https://pubmed.ncbi.nlm.nih.gov/?term=liver+ai").iconKey,
		).toBe("multiple");

		expect(
			detectPageItemType(makeDoc(), "https://pubmed.ncbi.nlm.nih.gov/12345678/").iconKey,
		).toBe("article");
	});

	test("identifies BBC News as newspaperArticle, Wikipedia as encyclopediaArticle, YouTube as video, and direct PDF as pdf", () => {
		const bbc = makeDoc({
			jsonLd: [JSON.stringify({ "@type": "NewsArticle", headline: "Example news" })],
		});
		expect(
			detectPageItemType(bbc, "https://www.bbc.co.uk/news/articles/c1234567890o"),
		).toMatchObject({
			itemType: "newspaperArticle",
			iconKey: "newspaper",
			label: "Newspaper Article",
		});

		expect(
			detectPageItemType(makeDoc(), "https://en.wikipedia.org/wiki/Liver_transplantation"),
		).toMatchObject({
			itemType: "encyclopediaArticle",
			iconKey: "encyclopedia",
			label: "Encyclopedia Article",
		});

		expect(
			detectPageItemType(makeDoc(), "https://www.youtube.com/watch?v=dQw4w9WgXcQ").iconKey,
		).toBe("video");

		const pdf = makeDoc({ contentType: "application/pdf" });
		expect(detectPageItemType(pdf, "https://example.org/files/paper.pdf")).toEqual({
			itemType: "pdf",
			iconKey: "pdf",
			label: "PDF Document",
			isPdf: true,
			hasPdf: true,
		});
	});

	test("identifies books, blog posts, and falls back to webpage", () => {
		const book = makeDoc({ metas: [{ name: "citation_isbn", content: "978-0-13-110362-7" }] });
		expect(detectPageItemType(book, "https://books.example/c-book").iconKey).toBe("book");

		const blog = makeDoc({
			jsonLd: [JSON.stringify({ "@type": "BlogPosting", headline: "Notes" })],
		});
		expect(detectPageItemType(blog, "https://engineering.example/blog/post").iconKey).toBe("blog");

		expect(detectPageItemType(makeDoc(), "https://example.org/")).toEqual({
			itemType: "webpage",
			iconKey: "webpage",
			label: "Web Page",
			isPdf: false,
			hasPdf: false,
		});

		expect(iconKeyForItemType("unknownType")).toBe("webpage");
		expect(labelForItemType("conferencePaper")).toBe("Conference Paper");
	});
});

describe("detectPageItemType — identifiers and canonical URL", () => {
	test("reads the canonical URL and resolves a relative href against the page URL", () => {
		const relative = makeDoc({ links: [{ rel: "canonical", href: "/articles/42" }] });
		expect(detectPageItemType(relative, "https://journal.example/a?utm=1").canonicalUrl).toBe(
			"https://journal.example/articles/42",
		);

		const absolute = makeDoc({
			links: [{ rel: "canonical", href: "https://doi.example/canonical" }],
		});
		expect(detectPageItemType(absolute, "https://journal.example/a").canonicalUrl).toBe(
			"https://doi.example/canonical",
		);

		const nonHttp = makeDoc({ links: [{ rel: "canonical", href: "javascript:void(0)" }] });
		expect(detectPageItemType(nonHttp, "https://journal.example/a")).not.toHaveProperty(
			"canonicalUrl",
		);
		expect(detectPageItemType(makeDoc(), "https://journal.example/a")).not.toHaveProperty(
			"canonicalUrl",
		);
	});

	test("reads the DOI from citation_doi, prism.doi, dc.identifier, and the URL path", () => {
		const doiOf = (doc: Document, url = "https://journal.example/a") =>
			detectPageItemType(doc, url).doi;

		expect(
			doiOf(makeDoc({ metas: [{ name: "citation_doi", content: "10.1000/abc.123" }] })),
		).toBe("10.1000/abc.123");
		expect(
			doiOf(makeDoc({ metas: [{ name: "citation_doi", content: "doi:10.1000/abc.123" }] })),
		).toBe("10.1000/abc.123");
		expect(
			doiOf(
				makeDoc({ metas: [{ name: "citation_doi", content: "https://doi.org/10.1000/abc.123" }] }),
			),
		).toBe("10.1000/abc.123");
		expect(doiOf(makeDoc({ metas: [{ name: "prism.doi", content: "10.5555/prism.1" }] }))).toBe(
			"10.5555/prism.1",
		);
		// Several dc.identifier tags: skip the ISSN, take the DOI.
		expect(
			doiOf(
				makeDoc({
					metas: [
						{ name: "dc.identifier", content: "ISSN 1234-5678" },
						{ name: "DC.Identifier", content: "doi:10.2222/dc.7" },
					],
				}),
			),
		).toBe("10.2222/dc.7");
		expect(
			doiOf(makeDoc(), "https://onlinelibrary.wiley.com/doi/full/10.1002/abc.12345?af=R"),
		).toBe("10.1002/abc.12345");
		expect(doiOf(makeDoc(), "https://pubs.example.org/doi/10.1021%2Facs.jmedchem.1c00001")).toBe(
			"10.1021/acs.jmedchem.1c00001",
		);
		expect(doiOf(makeDoc(), "https://journal.example/doi/pdf/10.1038/s41586-020-2649-2#page=2")).toBe(
			"10.1038/s41586-020-2649-2",
		);
		// Meta wins over the URL, and a page with no DOI has none.
		expect(
			doiOf(
				makeDoc({ metas: [{ name: "citation_doi", content: "10.1000/meta" }] }),
				"https://x.example/doi/10.9999/url",
			),
		).toBe("10.1000/meta");
		expect(detectPageItemType(makeDoc(), "https://example.org/")).not.toHaveProperty("doi");
	});

	test("reads the PMID from citation_pmid and PubMed URLs, ignoring non-numeric values", () => {
		expect(
			detectPageItemType(
				makeDoc({ metas: [{ name: "citation_pmid", content: "31452104" }] }),
				"https://journal.example/a",
			).pmid,
		).toBe("31452104");
		expect(
			detectPageItemType(makeDoc(), "https://pubmed.ncbi.nlm.nih.gov/12345678/").pmid,
		).toBe("12345678");
		expect(
			detectPageItemType(
				makeDoc({ metas: [{ name: "citation_pmid", content: "not-a-number" }] }),
				"https://journal.example/a",
			),
		).not.toHaveProperty("pmid");
	});

	test("reads the arXiv ID from citation_arxiv_id and abs/pdf URLs, stripping .pdf", () => {
		expect(
			detectPageItemType(
				makeDoc({ metas: [{ name: "citation_arxiv_id", content: "arXiv:2101.00001v2" }] }),
				"https://mirror.example/p",
			).arxivId,
		).toBe("2101.00001v2");
		expect(detectPageItemType(makeDoc(), "https://arxiv.org/abs/2101.00001v2").arxivId).toBe(
			"2101.00001v2",
		);
		const pdfDoc = makeDoc({ contentType: "application/pdf" });
		expect(detectPageItemType(pdfDoc, "https://arxiv.org/pdf/2101.00001.pdf?download=1").arxivId).toBe(
			"2101.00001",
		);
		expect(detectPageItemType(makeDoc(), "https://arxiv.org/abs/hep-th/9901001").arxivId).toBe(
			"hep-th/9901001",
		);
	});

	test("listing pages never expose a single item's identifiers", () => {
		const scholar = makeDoc({
			selectorCounts: { ".gs_r.gs_or": 5 },
			metas: [{ name: "citation_doi", content: "10.1000/stray" }],
			links: [{ rel: "canonical", href: "https://scholar.google.com/scholar" }],
		});
		const result = detectPageItemType(scholar, "https://scholar.google.com/scholar?q=x");
		expect(result.itemType).toBe("multiple");
		expect(result).not.toHaveProperty("doi");
		expect(result).not.toHaveProperty("canonicalUrl");
	});
});

describe("detectPageItemType — PDF availability hints", () => {
	test("flags arXiv abstract pages and bioRxiv / medRxiv content pages, but not arXiv listings", () => {
		expect(detectPageItemType(makeDoc(), "https://arxiv.org/abs/2101.00001").hasPdf).toBe(true);
		expect(
			detectPageItemType(makeDoc(), "https://www.biorxiv.org/content/10.1101/2020.01.01.123456v1")
				.hasPdf,
		).toBe(true);
		expect(
			detectPageItemType(makeDoc(), "https://www.medrxiv.org/content/10.1101/2020.01.01.123456v2.full")
				.hasPdf,
		).toBe(true);
		expect(detectPageItemType(makeDoc(), "https://arxiv.org/list/cs.AI/recent").hasPdf).toBe(false);
	});

	test("recognizes bepress_citation_pdf_url metadata", () => {
		const doc = makeDoc({
			metas: [{ name: "bepress_citation_pdf_url", content: "https://repo.example/x.pdf" }],
		});
		expect(detectPageItemType(doc, "https://repo.example/x").hasPdf).toBe(true);
	});

	test.each([
		"/files/paper.pdf",
		"/content/pdf/10.1007/s1.pdf",
		"/pdf/10.1021/acs.1",
		"/doi/pdfdirect/10.1002/abc",
		"/pdfs/2020/paper",
		"/action/showPdf?pii=S0140",
		"/download?id=7&download=pdf",
		"/get?id=7&type=pdf",
	])("recognizes the publisher PDF link shape %s", (href: string) => {
		const doc = makeDoc({ anchors: [{ href }] });
		expect(detectPageItemType(doc, "https://journal.example/article/1").hasPdf).toBe(true);
	});

	test.each([
		{ "data-track-action": "download pdf", href: "/dl/1" },
		{ "data-test": "pdf-link", href: "/dl/1" },
		{ "aria-label": "Get PDF", href: "/dl/1" },
	])("recognizes an anchor carrying a PDF cue attribute %p", (attrs: Record<string, string>) => {
		const doc = makeDoc({ anchors: [attrs] });
		expect(detectPageItemType(doc, "https://journal.example/article/1").hasPdf).toBe(true);
	});

	test("ignores unrelated and non-http anchors", () => {
		const doc = makeDoc({
			anchors: [
				{ href: "/about" },
				{ href: "/article/2" },
				{ href: "/pdfx/readme" },
				{ href: "javascript:void(0)", "aria-label": "Download PDF" },
				{ href: "mailto:editor@example.org?subject=pdf" },
			],
		});
		expect(detectPageItemType(doc, "https://journal.example/article/1").hasPdf).toBe(false);
	});
});

describe("installPageDetector — pageDetected message", () => {
	test("includes canonicalUrl, doi, pmid, and arxivId in the message", () => {
		const sent: Array<Record<string, unknown>> = [];
		const g = globalThis as Record<string, unknown>;
		const saved = { chrome: g.chrome, document: g.document, window: g.window };
		try {
			g.chrome = {
				runtime: {
					sendMessage: (msg: Record<string, unknown>) => {
						sent.push(msg);
						return Promise.resolve();
					},
				},
			};
			g.document = makeDoc({
				metas: [
					{ name: "citation_doi", content: "10.1000/xyz" },
					{ name: "citation_pmid", content: "99" },
					{ name: "citation_arxiv_id", content: "2101.00001" },
					{ name: "citation_journal_title", content: "J" },
				],
				links: [{ rel: "canonical", href: "https://journal.example/canon" }],
			});
			g.window = {
				location: { href: "https://journal.example/a" },
				addEventListener: () => { },
			};

			installPageDetector();

			expect(sent).toHaveLength(1);
			expect(sent[0]).toMatchObject({
				type: "zinc:pageDetected",
				url: "https://journal.example/a",
				canonicalUrl: "https://journal.example/canon",
				doi: "10.1000/xyz",
				pmid: "99",
				arxivId: "2101.00001",
			});
		} finally {
			g.chrome = saved.chrome;
			g.document = saved.document;
			g.window = saved.window;
		}
	});
});
