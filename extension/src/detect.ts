// SPDX-License-Identifier: Apache-2.0

import { extractSearchResults } from "./multi_extract.ts";

export type ItemIconKey =
	| "article"
	| "preprint"
	| "pdf"
	| "book"
	| "newspaper"
	| "encyclopedia"
	| "blog"
	| "video"
	| "multiple"
	| "webpage";

export type DetectedItemType =
	| "journalArticle"
	| "preprint"
	| "pdf"
	| "book"
	| "bookSection"
	| "conferencePaper"
	| "thesis"
	| "report"
	| "manuscript"
	| "newspaperArticle"
	| "magazineArticle"
	| "encyclopediaArticle"
	| "blogPost"
	| "videoRecording"
	| "podcast"
	| "multiple"
	| "webpage";

export interface PageDetectionResult {
	itemType: DetectedItemType;
	iconKey: ItemIconKey;
	label: string;
	isPdf: boolean;
	hasPdf: boolean;
	/** Absolute `<link rel="canonical">` URL, when the page declares one. */
	canonicalUrl?: string;
	doi?: string;
	pmid?: string;
	arxivId?: string;
}

const DETECT_FLAG = "__ZINC_PAGE_DETECTOR_INSTALLED__";

const ITEM_TYPE_META: Record<string, { iconKey: ItemIconKey; label: string }> = {
	journalArticle: { iconKey: "article", label: "Journal Article" },
	conferencePaper: { iconKey: "article", label: "Conference Paper" },
	thesis: { iconKey: "article", label: "Thesis" },
	report: { iconKey: "article", label: "Report" },
	manuscript: { iconKey: "article", label: "Manuscript" },
	preprint: { iconKey: "preprint", label: "Preprint" },
	pdf: { iconKey: "pdf", label: "PDF Document" },
	attachment: { iconKey: "pdf", label: "PDF Document" },
	book: { iconKey: "book", label: "Book" },
	bookSection: { iconKey: "book", label: "Book Section" },
	newspaperArticle: { iconKey: "newspaper", label: "Newspaper Article" },
	magazineArticle: { iconKey: "newspaper", label: "Magazine Article" },
	encyclopediaArticle: { iconKey: "encyclopedia", label: "Encyclopedia Article" },
	dictionaryEntry: { iconKey: "encyclopedia", label: "Dictionary Entry" },
	blogPost: { iconKey: "blog", label: "Blog Post" },
	forumPost: { iconKey: "blog", label: "Forum Post" },
	videoRecording: { iconKey: "video", label: "Video" },
	podcast: { iconKey: "video", label: "Podcast" },
	audioRecording: { iconKey: "video", label: "Audio" },
	multiple: { iconKey: "multiple", label: "Multiple Items" },
	webpage: { iconKey: "webpage", label: "Web Page" },
};

export function iconKeyForItemType(itemType: string | undefined): ItemIconKey {
	if (!itemType) return "webpage";
	return ITEM_TYPE_META[itemType]?.iconKey ?? "webpage";
}

export function labelForItemType(itemType: string | undefined): string {
	if (!itemType) return "Web Page";
	return ITEM_TYPE_META[itemType]?.label ?? "Web Page";
}

function metaContent(doc: Document, selectors: readonly string[]): string | undefined {
	for (const sel of selectors) {
		const el = doc.querySelector<HTMLMetaElement>(sel);
		const val = el?.getAttribute("content")?.trim();
		if (val) return val;
	}
	return undefined;
}

function resolveHttpUrl(raw: string | null | undefined, baseUrl: string): URL | undefined {
	const trimmed = raw?.trim();
	if (!trimmed) return undefined;
	try {
		const resolved = new URL(trimmed, baseUrl);
		if (resolved.protocol === "http:" || resolved.protocol === "https:") return resolved;
	} catch {
		// ignore invalid URLs
	}
	return undefined;
}

/** True when an anchor target looks like a publisher PDF download link. */
function looksLikePdfLink(target: URL): boolean {
	const path = target.pathname.toLowerCase();
	if (/\.pdf$/.test(path)) return true;
	if (
		path.includes("/pdf/") ||
		path.endsWith("/pdf") ||
		path.includes("/pdfdirect/") ||
		path.includes("/pdfs/") ||
		path.includes("/action/showpdf")
	) {
		return true;
	}
	return (
		target.searchParams.get("download")?.toLowerCase() === "pdf" ||
		target.searchParams.get("type")?.toLowerCase() === "pdf"
	);
}

const PDF_ANCHOR_CUE_SELECTOR = [
	'a[href][data-track-action*="pdf" i]',
	'a[href][data-test*="pdf" i]',
	'a[href][aria-label*="pdf" i]',
].join(", ");

function hasPdfAttachmentHint(doc: Document, url: string): boolean {
	if (
		metaContent(doc, [
			'meta[name="citation_pdf_url" i]',
			'meta[name="eprints.document_url" i]',
			'meta[name="wkhealth_pdf_url" i]',
			'meta[name="bepress_citation_pdf_url" i]',
		])
	) {
		return true;
	}
	if (doc.querySelector('link[rel="alternate" i][type="application/pdf" i]') !== null) {
		return true;
	}

	let parsed: URL | null = null;
	try {
		parsed = new URL(url);
	} catch {
		parsed = null;
	}
	if (parsed) {
		const host = parsed.hostname.toLowerCase();
		const path = parsed.pathname.toLowerCase();
		if (hostMatches(host, "arxiv.org") && /^\/abs\/[^/]/.test(path)) return true;
		if (
			(hostMatches(host, "biorxiv.org") || hostMatches(host, "medrxiv.org")) &&
			path.startsWith("/content/")
		) {
			return true;
		}
	}

	const cueAnchors = doc.querySelectorAll<HTMLAnchorElement>(PDF_ANCHOR_CUE_SELECTOR);
	for (let i = 0; i < cueAnchors.length && i < 50; i++) {
		if (resolveHttpUrl(cueAnchors[i]!.getAttribute("href"), url)) return true;
	}

	const anchors = doc.querySelectorAll<HTMLAnchorElement>("a[href]");
	for (let i = 0; i < anchors.length && i < 250; i++) {
		const target = resolveHttpUrl(anchors[i]!.getAttribute("href"), url);
		if (target && looksLikePdfLink(target)) return true;
	}
	return false;
}

const DOI_PATTERN = /10\.\d{4,9}\/[^\s"<>]+/;

function normalizeDoi(raw: string | null | undefined): string | undefined {
	const value = raw?.trim();
	if (!value) return undefined;
	const match = DOI_PATTERN.exec(value);
	if (!match) return undefined;
	const doi = match[0].replace(/[/.,;]+$/, "");
	return doi || undefined;
}

function extractDoi(doc: Document, pathname: string): string | undefined {
	const fromMeta = metaContent(doc, [
		'meta[name="citation_doi" i]',
		'meta[name="prism.doi" i]',
	]);
	const normalizedMeta = normalizeDoi(fromMeta);
	if (normalizedMeta) return normalizedMeta;

	const dcIdentifiers = doc.querySelectorAll<HTMLMetaElement>('meta[name="dc.identifier" i]');
	for (let i = 0; i < dcIdentifiers.length; i++) {
		const content = dcIdentifiers[i]!.getAttribute("content")?.trim();
		if (content && /^(doi:\s*|https?:\/\/(dx\.)?doi\.org\/)?10\./i.test(content)) {
			const doi = normalizeDoi(content);
			if (doi) return doi;
		}
	}

	let decodedPath = pathname;
	try {
		decodedPath = decodeURIComponent(pathname);
	} catch {
		// keep the raw pathname
	}
	const fromPath = /\/doi\/(?:(?:full|abs|pdf|epdf|pdfdirect)\/)?(10\.\d{4,9}\/[^\s?#]+)/i.exec(
		decodedPath,
	);
	return normalizeDoi(fromPath?.[1]);
}

function extractPmid(doc: Document, url: string): string | undefined {
	const fromMeta = metaContent(doc, ['meta[name="citation_pmid" i]']);
	if (fromMeta && /^\d+$/.test(fromMeta)) return fromMeta;
	return /pubmed\.ncbi\.nlm\.nih\.gov\/(\d+)/i.exec(url)?.[1];
}

function extractArxivId(doc: Document, url: string): string | undefined {
	const fromMeta = metaContent(doc, ['meta[name="citation_arxiv_id" i]']);
	const cleanedMeta = fromMeta?.replace(/^arxiv:\s*/i, "").trim();
	if (cleanedMeta) return cleanedMeta;
	const fromUrl = /arxiv\.org\/(?:abs|pdf)\/([^\s?#]+)/i.exec(url)?.[1];
	const id = fromUrl?.replace(/\.pdf$/i, "").replace(/\/+$/, "");
	return id || undefined;
}

function extractCanonicalUrl(doc: Document, url: string): string | undefined {
	const href = doc.querySelector<HTMLLinkElement>('link[rel="canonical" i]')?.getAttribute("href");
	return resolveHttpUrl(href, url)?.href;
}

function collectJsonLdTypes(doc: Document): Set<string> {
	const types = new Set<string>();
	const scripts = doc.querySelectorAll<HTMLScriptElement>('script[type="application/ld+json" i]');
	const visit = (node: unknown, depth: number): void => {
		if (!node || typeof node !== "object" || depth > 5) return;
		if (Array.isArray(node)) {
			for (const entry of node) visit(entry, depth + 1);
			return;
		}
		const obj = node as Record<string, unknown>;
		const rawType = obj["@type"];
		if (typeof rawType === "string") {
			types.add(rawType.trim().toLowerCase());
		} else if (Array.isArray(rawType)) {
			for (const t of rawType) {
				if (typeof t === "string") types.add(t.trim().toLowerCase());
			}
		}
		if (Array.isArray(obj["@graph"])) {
			visit(obj["@graph"], depth + 1);
		}
		if (obj.mainEntity && typeof obj.mainEntity === "object") {
			visit(obj.mainEntity, depth + 1);
		}
	};

	for (let i = 0; i < scripts.length && i < 16; i++) {
		const raw = scripts[i]?.textContent?.trim();
		if (!raw || raw.length > 256_000) continue;
		try {
			visit(JSON.parse(raw), 0);
		} catch {
			// ignore invalid JSON-LD
		}
	}
	return types;
}

function buildResult(
	itemType: DetectedItemType,
	isPdf: boolean,
	hasPdf: boolean,
): PageDetectionResult {
	const meta = ITEM_TYPE_META[itemType] ?? ITEM_TYPE_META.webpage!;
	return {
		itemType,
		iconKey: meta.iconKey,
		label: meta.label,
		isPdf,
		hasPdf: isPdf || hasPdf,
	};
}

function hostMatches(host: string, domain: string): boolean {
	return host === domain || host.endsWith(`.${domain}`);
}

const NEWS_DOMAINS = [
	"bbc.co.uk",
	"bbc.com",
	"nytimes.com",
	"theguardian.com",
	"reuters.com",
	"washingtonpost.com",
	"apnews.com",
	"ft.com",
	"economist.com",
	"wsj.com",
	"bloomberg.com",
	"aljazeera.com",
	"npr.org",
	"cnn.com",
];

const SCHOLARLY_ARTICLE_DOMAINS = [
	"thelancet.com",
	"nature.com",
	"nejm.org",
	"bmj.com",
	"jamanetwork.com",
	"sciencedirect.com",
	"link.springer.com",
	"onlinelibrary.wiley.com",
	"academic.oup.com",
	"plos.org",
	"journals.plos.org",
	"cell.com",
	"science.org",
	"pmc.ncbi.nlm.nih.gov",
];

const PREPRINT_DOMAINS = ["arxiv.org", "biorxiv.org", "medrxiv.org", "ssrn.com", "osf.io"];

/**
 * Pure, read-only item-type classifier for the current document.
 * Never makes network requests or serializes page bodies.
 */
export function detectPageItemType(doc: Document, url: string): PageDetectionResult {
	const result = classifyPage(doc, url);
	// Listing pages describe many items, so a single identifier would be misleading.
	if (result.itemType === "multiple") return result;

	let pathname = "";
	try {
		pathname = new URL(url).pathname;
	} catch {
		pathname = "";
	}
	const canonicalUrl = extractCanonicalUrl(doc, url);
	const doi = extractDoi(doc, pathname);
	const pmid = extractPmid(doc, url);
	const arxivId = extractArxivId(doc, url);
	return {
		...result,
		...(canonicalUrl ? { canonicalUrl } : {}),
		...(doi ? { doi } : {}),
		...(pmid ? { pmid } : {}),
		...(arxivId ? { arxivId } : {}),
	};
}

function classifyPage(doc: Document, url: string): PageDetectionResult {
	let parsed: URL | null = null;
	try {
		parsed = new URL(url);
	} catch {
		parsed = null;
	}
	const host = parsed?.hostname.toLowerCase() ?? "";
	const pathname = parsed?.pathname ?? "";
	const lowerPath = pathname.toLowerCase();

	// 1. Direct PDF view
	const isDirectPdf =
		doc.contentType === "application/pdf" ||
		doc.querySelector('embed[type="application/pdf"]') !== null ||
		/\.pdf$/i.test(pathname);
	if (isDirectPdf) {
		return buildResult("pdf", true, true);
	}

	const hasPdf = hasPdfAttachmentHint(doc, url);

	// 2. Multi-item search/listing pages (folder icon)
	if (
		host.startsWith("scholar.google.") &&
		(doc.querySelectorAll(".gs_r.gs_or").length >= 2 || lowerPath.startsWith("/scholar"))
	) {
		return buildResult("multiple", false, false);
	}
	if (
		hostMatches(host, "pubmed.ncbi.nlm.nih.gov") &&
		doc.querySelectorAll(".docsum-wrap, article.full-docsum").length >= 2
	) {
		return buildResult("multiple", false, false);
	}
	if (
		hostMatches(host, "arxiv.org") &&
		(lowerPath.startsWith("/list/") || lowerPath.startsWith("/search"))
	) {
		return buildResult("multiple", false, false);
	}
	if (
		(hostMatches(host, "europepmc.org") || hostMatches(host, "sciencedirect.com")) &&
		lowerPath.startsWith("/search")
	) {
		return buildResult("multiple", false, false);
	}

	// 3. Preprints (arXiv, bioRxiv, medRxiv)
	const citationArxiv = metaContent(doc, ['meta[name="citation_arxiv_id" i]']);
	if (
		citationArxiv ||
		(hostMatches(host, "arxiv.org") && lowerPath.startsWith("/abs/")) ||
		((hostMatches(host, "biorxiv.org") || hostMatches(host, "medrxiv.org")) &&
			lowerPath.includes("/content/"))
	) {
		return buildResult("preprint", false, hasPdf);
	}

	// 4. Scholarly Highwire / Dublin Core / PRISM meta tags
	if (metaContent(doc, ['meta[name="citation_dissertation_institution" i]'])) {
		return buildResult("thesis", false, hasPdf);
	}
	if (metaContent(doc, ['meta[name="citation_conference_title" i]'])) {
		return buildResult("conferencePaper", false, hasPdf);
	}
	if (metaContent(doc, ['meta[name="citation_inbook_title" i]'])) {
		return buildResult("bookSection", false, hasPdf);
	}
	const hasJournalMeta = Boolean(
		metaContent(doc, [
			'meta[name="citation_journal_title" i]',
			'meta[name="citation_journal_abbrev" i]',
			'meta[name="citation_pmid" i]',
			'meta[name="citation_doi" i]',
			'meta[name="prism.publicationname" i]',
			'meta[name="dc.identifier" i][content^="10."]',
			'meta[name="dc.identifier" i][content^="doi:" i]',
		]),
	);
	if (hasJournalMeta) {
		if (PREPRINT_DOMAINS.some((d) => hostMatches(host, d))) {
			return buildResult("preprint", false, hasPdf);
		}
		return buildResult("journalArticle", false, hasPdf);
	}
	if (
		metaContent(doc, [
			'meta[name="citation_book_title" i]',
			'meta[name="citation_isbn" i]',
		])
	) {
		return buildResult("book", false, hasPdf);
	}

	// 5. Well-known academic & encyclopedia URL structures
	if (hostMatches(host, "wikipedia.org") || hostMatches(host, "britannica.com")) {
		return buildResult("encyclopediaArticle", false, hasPdf);
	}
	if (hostMatches(host, "pubmed.ncbi.nlm.nih.gov") && /^\/\d+\/?$/.test(pathname)) {
		return buildResult("journalArticle", false, hasPdf);
	}
	if (
		SCHOLARLY_ARTICLE_DOMAINS.some((d) => hostMatches(host, d)) &&
		/\/(article|articles|journals|doi|content|science\/article)\b/i.test(pathname)
	) {
		return buildResult("journalArticle", false, hasPdf);
	}

	// 6. JSON-LD structured data
	const ldTypes = collectJsonLdTypes(doc);
	if (ldTypes.has("scholarlyarticle") || ldTypes.has("medicalscholarlyarticle")) {
		return buildResult("journalArticle", false, hasPdf);
	}
	if (
		ldTypes.has("newsarticle") ||
		ldTypes.has("reportagenewsarticle") ||
		ldTypes.has("analysisnewsarticle")
	) {
		return buildResult("newspaperArticle", false, hasPdf);
	}
	if (ldTypes.has("book")) {
		return buildResult("book", false, hasPdf);
	}
	if (ldTypes.has("blogposting")) {
		return buildResult("blogPost", false, hasPdf);
	}
	if (ldTypes.has("podcastepisode") || ldTypes.has("audioobject")) {
		return buildResult("podcast", false, hasPdf);
	}
	if (ldTypes.has("videoobject")) {
		return buildResult("videoRecording", false, hasPdf);
	}

	// 7. Well-known video, book, and news domains + OpenGraph hints
	if (
		(hostMatches(host, "youtube.com") && lowerPath.startsWith("/watch")) ||
		hostMatches(host, "youtu.be") ||
		(hostMatches(host, "vimeo.com") && /^\/\d+/.test(pathname))
	) {
		return buildResult("videoRecording", false, hasPdf);
	}
	if (
		(host.startsWith("books.google.") && (lowerPath.includes("/books") || parsed?.searchParams.has("id"))) ||
		(hostMatches(host, "worldcat.org") && lowerPath.includes("/title/")) ||
		(hostMatches(host, "goodreads.com") && lowerPath.includes("/book/"))
	) {
		return buildResult("book", false, hasPdf);
	}
	if (
		NEWS_DOMAINS.some((d) => hostMatches(host, d)) &&
		(lowerPath.includes("/news") ||
			lowerPath.includes("/article") ||
			ldTypes.has("article") ||
			Boolean(metaContent(doc, ['meta[property="article:published_time" i]'])))
	) {
		return buildResult("newspaperArticle", false, hasPdf);
	}

	const ogType = metaContent(doc, ['meta[property="og:type" i]'])?.toLowerCase();
	if (ogType === "book" || ogType === "books.book") {
		return buildResult("book", false, hasPdf);
	}
	if (ogType?.startsWith("video")) {
		return buildResult("videoRecording", false, hasPdf);
	}
	if (
		ogType === "article" &&
		(hostMatches(host, "medium.com") ||
			hostMatches(host, "substack.com") ||
			lowerPath.includes("/blog/"))
	) {
		return buildResult("blogPost", false, hasPdf);
	}

	return buildResult("webpage", false, hasPdf);
}

/**
 * Passive document-idle detector that notifies the background service worker whenever
 * the current page's detected item type changes (including SPA route changes).
 */
export function installPageDetector(): void {
	if (typeof window === "undefined" || typeof document === "undefined") return;
	const win = window as unknown as Record<string, unknown>;
	if (win[DETECT_FLAG]) return;
	win[DETECT_FLAG] = true;

	let lastSignature = "";
	let debounceTimer: ReturnType<typeof setTimeout> | null = null;

	const report = (): void => {
		const url = window.location.href;
		if (!/^https?:/i.test(url)) return;
		const detected = detectPageItemType(document, url);
		const sig = [
			url,
			detected.itemType,
			detected.isPdf ? 1 : 0,
			detected.hasPdf ? 1 : 0,
			detected.canonicalUrl ?? "",
			detected.doi ?? "",
			detected.pmid ?? "",
			detected.arxivId ?? "",
		].join("|");
		if (sig === lastSignature) return;
		lastSignature = sig;
		try {
			const maybePromise = globalThis.chrome?.runtime?.sendMessage({
				type: "zinc:pageDetected",
				url,
				...detected,
			});
			if (maybePromise && typeof (maybePromise as Promise<unknown>).catch === "function") {
				(maybePromise as Promise<unknown>).catch(() => {
					// Service worker may be asleep or extension reloaded.
				});
			}
		} catch {
			// Non-fatal in disconnected extension contexts.
		}
	};

	const scheduleReport = (): void => {
		if (debounceTimer !== null) clearTimeout(debounceTimer);
		debounceTimer = setTimeout(() => {
			debounceTimer = null;
			report();
		}, 150);
	};

	// Initial detection at document_idle
	report();

	// Answer read-only search-result listing requests immediately without requiring scripting injection.
	globalThis.chrome?.runtime?.onMessage?.addListener((message, _sender, sendResponse) => {
		if (!message || typeof message !== "object") return false;
		if ((message as { type?: unknown }).type !== "zinc:extractSearchResults") return false;
		if (win.__ZINC_CONTENT_SCRIPT_INSTALLED__) return false;
		try {
			sendResponse({
				ok: true,
				items: extractSearchResults(document, window.location.href),
			});
		} catch (err) {
			sendResponse({
				ok: false,
				error: err instanceof Error ? err.message : String(err),
			});
		}
		return false;
	});

	// Re-detect on SPA history navigation
	window.addEventListener("popstate", scheduleReport);
	window.addEventListener("hashchange", scheduleReport);

	// Observe `<head>` metadata changes (e.g. client-side rendered pages injecting citation_* or JSON-LD)
	if (typeof MutationObserver !== "undefined" && document.head) {
		const observer = new MutationObserver(() => {
			scheduleReport();
		});
		observer.observe(document.head, { childList: true, subtree: false });
	}
}

if (typeof window !== "undefined" && typeof document !== "undefined") {
	installPageDetector();
}
