// SPDX-License-Identifier: Apache-2.0

/**
 * Clean-room multi-item extractor for academic search result pages.
 *
 * Pure DOM reads: it never mutates the page and never touches `window`, so it runs in the
 * content script and in unit tests against any `Document`-shaped object that supports
 * `querySelector(All)`, `getAttribute`, `textContent`, `parentElement`, and `nextElementSibling`.
 *
 * Supported sites: Google Scholar, PubMed, arXiv (`/list/` and `/search/`), and Europe PMC.
 */

export interface SearchResultCandidate {
	/** Stable per-page id (`r1`, `r2`, ...) used by the popup to track the selection. */
	id: string;
	title: string;
	authors?: string;
	venue?: string;
	year?: string;
	url?: string;
	/** DOI (`10.…`), `PMID:<digits>`, `arXiv:<id>`, or `PMC<digits>`; saved via metadata lookup. */
	identifier?: string;
	/** Direct, browser-fetchable PDF link when the result page exposes one. */
	pdfUrl?: string;
	itemType?: string;
}

/** Upper bound on candidates returned per page, so the picker stays usable. */
export const MAX_SEARCH_RESULTS = 50;

type Draft = Omit<SearchResultCandidate, "id">;

const YEAR_RE = /\b(?:19|20)\d{2}\b/;

function clean(text: string | null | undefined): string {
	return (text ?? "").replace(/\s+/g, " ").trim();
}

function textOf(el: Element | null | undefined): string {
	return el ? clean(el.textContent) : "";
}

function httpUrl(raw: string | null | undefined, base: string): string | undefined {
	const value = clean(raw);
	if (!value || /^(?:javascript|data|mailto):/i.test(value)) return undefined;
	try {
		const parsed = new URL(value, base);
		return parsed.protocol === "http:" || parsed.protocol === "https:" ? parsed.href : undefined;
	} catch {
		return undefined;
	}
}

function hostMatches(host: string, domain: string): boolean {
	return host === domain || host.endsWith(`.${domain}`);
}

/** Collects candidates in page order, de-duplicating by `identifier || url || title`. */
class Collector {
	readonly items: SearchResultCandidate[] = [];
	private readonly seen = new Set<string>();

	get full(): boolean {
		return this.items.length >= MAX_SEARCH_RESULTS;
	}

	add(draft: Draft): void {
		if (this.full) return;
		const title = clean(draft.title);
		if (!title) return;
		const key = (draft.identifier || draft.url || title).toLowerCase();
		if (this.seen.has(key)) return;
		this.seen.add(key);

		const item: SearchResultCandidate = { id: `r${this.items.length + 1}`, title };
		for (const field of [
			"authors",
			"venue",
			"year",
			"url",
			"identifier",
			"pdfUrl",
			"itemType",
		] as const) {
			const value = clean(draft[field]);
			if (value) item[field] = value;
		}
		this.items.push(item);
	}
}

function stripPrefix(text: string, label: RegExp): string {
	return clean(text.replace(label, ""));
}

/** Derive a library-resolvable identifier from a result link (DOI, arXiv, or PubMed URL). */
function identifierFromUrl(url: string): { identifier: string; itemType?: string } | undefined {
	const doi = url.match(/^https?:\/\/(?:dx\.)?doi\.org\/(10\.\d{4,9}\/[^\s?#]+)/i);
	if (doi) {
		try {
			return { identifier: decodeURIComponent(doi[1]!) };
		} catch {
			return { identifier: doi[1]! };
		}
	}
	const arxiv = url.match(/^https?:\/\/(?:www\.)?arxiv\.org\/(?:abs|pdf)\/([^\s?#]+?)(?:\.pdf)?$/i);
	if (arxiv) {
		return { identifier: `arXiv:${arxiv[1]!.replace(/v\d+$/i, "")}`, itemType: "preprint" };
	}
	const pubmed = url.match(/^https?:\/\/pubmed\.ncbi\.nlm\.nih\.gov\/(\d+)/i);
	if (pubmed) return { identifier: `PMID:${pubmed[1]}`, itemType: "journalArticle" };
	return undefined;
}

// ---------------------------------------------------------------------------
// Google Scholar
// ---------------------------------------------------------------------------

const SCHOLAR_TAG_RE = /^(?:\s*\[(?:PDF|HTML|BOOK|B|CITATION|C)\])+\s*/i;

function pickScholarPdf(row: Element, base: string): string | undefined {
	const anchors = Array.from(row.querySelectorAll(".gs_or_ggsm a[href]"));
	let fallback: string | undefined;
	for (const anchor of anchors) {
		const href = httpUrl(anchor.getAttribute("href"), base);
		if (!href) continue;
		const label = textOf(anchor);
		if (/^\[PDF\]/i.test(label) || /\.pdf(?:[?#]|$)/i.test(href)) return href;
		// `[HTML] from …` links are not PDFs; an unlabeled right-hand link is the best guess.
		if (!/^\[[A-Z]+\]/i.test(label)) fallback ??= href;
	}
	return fallback;
}

function extractScholar(doc: Document, base: string, out: Collector): void {
	for (const row of Array.from(doc.querySelectorAll(".gs_r.gs_or"))) {
		if (out.full) return;
		const heading = row.querySelector(".gs_rt");
		if (!heading) continue;
		const link = heading.querySelector("a[href]");
		const headingText = textOf(heading);
		const title = clean((textOf(link) || headingText).replace(SCHOLAR_TAG_RE, ""));
		if (!title) continue;
		const url = link ? httpUrl(link.getAttribute("href"), base) : undefined;

		let authors: string | undefined;
		let venue: string | undefined;
		let year: string | undefined;
		const byline = textOf(row.querySelector(".gs_a"));
		if (byline) {
			const parts = byline.split(/\s-\s/).map((part) => part.trim());
			authors = parts[0];
			const middle = parts[1] ?? "";
			venue = clean(middle.replace(/,?\s*\b(?:19|20)\d{2}\b\s*$/, ""));
			year = (byline.match(YEAR_RE) ?? [])[0];
		}

		let pdfUrl = pickScholarPdf(row, base);
		if (!pdfUrl && url && /^\s*\[PDF\]/i.test(headingText)) pdfUrl = url;

		const derived = url ? identifierFromUrl(url) : undefined;
		out.add({
			title,
			authors,
			venue,
			year,
			url,
			pdfUrl,
			identifier: derived?.identifier,
			itemType: derived?.itemType,
		});
	}
}

// ---------------------------------------------------------------------------
// PubMed
// ---------------------------------------------------------------------------

function extractPubMed(doc: Document, base: string, out: Collector): void {
	for (const row of Array.from(doc.querySelectorAll(".docsum-wrap, article.full-docsum"))) {
		if (out.full) return;
		const link = row.querySelector("a.docsum-title");
		const title = textOf(link);
		if (!title) continue;
		const url = httpUrl(link?.getAttribute("href"), base);

		const pmid =
			(textOf(row.querySelector(".docsum-pmid")).match(/\d+/) ?? [])[0] ||
			(
				clean(
					row.getAttribute("data-article-id") ??
					row.querySelector("[data-article-id]")?.getAttribute("data-article-id"),
				).match(/\d+/) ?? []
			)[0] ||
			(url?.match(/\/(\d+)(?:[/?#]|$)/) ?? [])[1];

		const authors =
			textOf(row.querySelector(".docsum-authors.full-authors")) ||
			textOf(row.querySelector(".docsum-authors.short-authors"));

		const citation = textOf(
			row.querySelector(".docsum-journal-citation, .full-journal-citation"),
		);
		const year = (citation.match(YEAR_RE) ?? [])[0];
		const venue = clean(
			(citation.match(/^(.*?)\.\s+(?:19|20)\d{2}\b/) ?? citation.match(/^(.*?)\.(?:\s|$)/) ?? [])[1],
		);

		out.add({
			title,
			authors,
			venue,
			year,
			url,
			identifier: pmid ? `PMID:${pmid}` : undefined,
			itemType: "journalArticle",
		});
	}
}

// ---------------------------------------------------------------------------
// arXiv
// ---------------------------------------------------------------------------

/** `YYMM.NNNNN` and legacy `archive/YYMMNNN` ids encode the first submission year. */
function arxivYear(id: string): string | undefined {
	const modern = id.match(/^(\d{2})\d{2}\.\d{4,5}/);
	const legacy = id.match(/\/(\d{2})\d{2}\d{3}$/);
	const yy = modern?.[1] ?? legacy?.[1];
	if (!yy) return undefined;
	const n = Number(yy);
	return String(n >= 91 && !modern ? 1900 + n : 2000 + n);
}

function arxivId(anchor: Element | null | undefined): string | undefined {
	const href = anchor?.getAttribute("href") ?? "";
	const m = href.match(/\/abs\/([^\s?#]+)/);
	return m ? m[1]!.replace(/v\d+$/i, "") : undefined;
}

function addArxiv(out: Collector, id: string, title: string, authors: string): void {
	out.add({
		title,
		authors,
		year: arxivYear(id),
		url: `https://arxiv.org/abs/${id}`,
		pdfUrl: `https://arxiv.org/pdf/${id}.pdf`,
		identifier: `arXiv:${id}`,
		itemType: "preprint",
	});
}

function extractArxivList(doc: Document, out: Collector): void {
	for (const dt of Array.from(doc.querySelectorAll("dt"))) {
		if (out.full) return;
		const id = arxivId(dt.querySelector('a[href*="/abs/"]'));
		if (!id) continue;
		let dd: Element | null = dt.nextElementSibling;
		while (dd && dd.tagName.toUpperCase() !== "DD") {
			if (dd.tagName.toUpperCase() === "DT") {
				dd = null;
				break;
			}
			dd = dd.nextElementSibling;
		}
		if (!dd) continue;
		const title = stripPrefix(textOf(dd.querySelector(".list-title")), /^Title:\s*/i);
		const authors = stripPrefix(textOf(dd.querySelector(".list-authors")), /^Authors?:\s*/i);
		addArxiv(out, id, title, authors);
	}
}

function extractArxivSearch(doc: Document, out: Collector): void {
	for (const row of Array.from(doc.querySelectorAll("li.arxiv-result"))) {
		if (out.full) return;
		const id = arxivId(row.querySelector('p.list-title a[href*="/abs/"]'));
		if (!id) continue;
		const title = textOf(row.querySelector("p.title"));
		const authors = stripPrefix(textOf(row.querySelector("p.authors")), /^Authors?:\s*/i);
		addArxiv(out, id, title, authors);
	}
}

// ---------------------------------------------------------------------------
// Europe PMC
// ---------------------------------------------------------------------------

const EPMC_ARTICLE_RE = /\/article\/([A-Za-z]{2,4})\/([^/?#\s]+)/;
const EPMC_LABEL_RE =
	/^(?:(?:pdf|html|full text|free full text|abstract|europe pmc|see all|cited by|citations?|references|more|open access|preprint)\b|\d+$)/i;

interface EpmcGroup {
	source: string;
	id: string;
	anchors: Element[];
}

/**
 * Widest ancestor of a result's title link that holds no other result's title link: the row
 * that also carries the authors and journal line.
 */
function epmcContainer(anchor: Element, keyOf: Map<Element, string>, key: string): Element {
	let node = anchor;
	for (let depth = 0; depth < 6; depth++) {
		const parent = node.parentElement;
		if (!parent || /^(?:BODY|HTML)$/i.test(parent.tagName)) break;
		const foreign = Array.from(parent.querySelectorAll('a[href*="/article/"]')).some((a) => {
			const other = keyOf.get(a);
			return other !== undefined && other !== key;
		});
		if (foreign) break;
		node = parent;
	}
	return node;
}

function epmcTitleAnchor(group: EpmcGroup): Element | undefined {
	const candidates = group.anchors.filter((a) => {
		const text = textOf(a);
		return text.length > 0 && !EPMC_LABEL_RE.test(text);
	});
	return (
		candidates.find((a) => /title/i.test(a.getAttribute("class") ?? "")) ??
		candidates.sort((a, b) => textOf(b).length - textOf(a).length)[0]
	);
}

function extractEuropePmc(doc: Document, base: string, out: Collector): void {
	const groups = new Map<string, EpmcGroup>();
	for (const anchor of Array.from(doc.querySelectorAll('a[href*="/article/"]'))) {
		const m = (anchor.getAttribute("href") ?? "").match(EPMC_ARTICLE_RE);
		if (!m) continue;
		const source = m[1]!.toUpperCase();
		const id = m[2]!;
		const key = `${source}/${id}`;
		const group = groups.get(key) ?? { source, id, anchors: [] };
		group.anchors.push(anchor);
		groups.set(key, group);
	}

	// Only anchors that carry a title count as results; "PDF" / "Free full text" links do not.
	const titleAnchors = new Map<string, Element>();
	const keyOf = new Map<Element, string>();
	for (const [key, group] of groups) {
		const anchor = epmcTitleAnchor(group);
		if (!anchor) continue;
		titleAnchors.set(key, anchor);
		keyOf.set(anchor, key);
	}

	for (const [key, best] of titleAnchors) {
		if (out.full) return;
		const group = groups.get(key)!;
		const title = textOf(best);

		const container = epmcContainer(best, keyOf, key);
		const authors = stripPrefix(textOf(container.querySelector('[class*="author"]')), /^Authors?:\s*/i);
		const journalText = textOf(container.querySelector('[class*="journal"]'));
		const yearText = textOf(container.querySelector('[class*="year"], [class*="date"]'));
		const year =
			(yearText.match(YEAR_RE) ?? journalText.match(YEAR_RE) ?? [])[0] ??
			(textOf(container).replace(title, "").match(YEAR_RE) ?? [])[0];
		const venue = clean(journalText.replace(/[,.;\s]*\b(?:19|20)\d{2}\b.*$/, ""));

		const resolved = httpUrl(best.getAttribute("href"), base);
		let url = resolved;
		if (resolved) {
			const parsed = new URL(resolved);
			parsed.search = "";
			parsed.hash = "";
			url = parsed.href;
		}

		let identifier: string | undefined;
		let itemType: string | undefined = "journalArticle";
		if (group.source === "MED" && /^\d+$/.test(group.id)) {
			identifier = `PMID:${group.id}`;
		} else if (group.source === "PMC") {
			identifier = /^PMC/i.test(group.id) ? group.id.toUpperCase() : `PMC${group.id}`;
		} else if (group.source === "PPR") {
			itemType = "preprint";
		} else {
			itemType = undefined;
		}

		out.add({ title, authors, venue, year, url, identifier, itemType });
	}
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/**
 * Extract the result rows of a supported search page; returns `[]` on other pages.
 * Results are de-duplicated by `identifier || url || title` and capped at
 * {@link MAX_SEARCH_RESULTS}.
 */
export function extractSearchResults(doc: Document, url: string): SearchResultCandidate[] {
	let parsed: URL;
	try {
		parsed = new URL(url);
	} catch {
		return [];
	}
	const host = parsed.hostname.toLowerCase();
	const path = parsed.pathname.toLowerCase();
	const out = new Collector();

	if (host.startsWith("scholar.google.")) {
		extractScholar(doc, url, out);
	} else if (hostMatches(host, "pubmed.ncbi.nlm.nih.gov")) {
		extractPubMed(doc, url, out);
	} else if (hostMatches(host, "arxiv.org")) {
		if (path.startsWith("/list/")) extractArxivList(doc, out);
		else if (path.startsWith("/search")) extractArxivSearch(doc, out);
	} else if (hostMatches(host, "europepmc.org") && path.startsWith("/search")) {
		extractEuropePmc(doc, url, out);
	}
	return out.items;
}
