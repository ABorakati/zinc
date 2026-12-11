// SPDX-License-Identifier: Apache-2.0

import { describe, expect, test } from "bun:test";
import { detectPageItemType, iconKeyForItemType, labelForItemType } from "../src/detect.ts";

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
	hasPdfEmbed?: boolean;
	selectorCounts?: Record<string, number>;
}

function makeDoc(spec: MockDocSpec = {}): Document {
	const metas = (spec.metas ?? []).map((a) => el(a));
	const links = (spec.links ?? []).map((a) => el(a));
	const jsonLdNodes = (spec.jsonLd ?? []).map((txt) => el({ type: "application/ld+json" }, txt));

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
