// SPDX-License-Identifier: Apache-2.0

import { describe, expect, test } from "bun:test";
import {
	cleanPdfTitleFromUrl,
	extractHintsFromPdfBytes,
	extractUrlIdentifiers,
	lookupMetadataForPdfHints,
} from "../src/pdf_metadata.ts";
import { ZincTransport } from "../src/transport.ts";
import { DEFAULT_SETTINGS, type ExtensionSettings, type PortLike } from "../src/types.ts";

function jsonResponse(data: unknown, status = 200): Response {
	return new Response(JSON.stringify(data), {
		status,
		headers: { "content-type": "application/json" },
	});
}

function makeFakeBrowserPort(
	handler: (req: { http: string; path: string; body?: unknown }) => {
		status: number;
		data: unknown;
	},
): PortLike {
	const msgListeners: Array<(msg: unknown) => void> = [];
	const discListeners: Array<() => void> = [];
	return {
		name: "zinc-db",
		onMessage: {
			addListener: (fn) => msgListeners.push(fn),
			removeListener: (fn) => {
				const i = msgListeners.indexOf(fn);
				if (i >= 0) msgListeners.splice(i, 1);
			},
		},
		onDisconnect: {
			addListener: (fn) => discListeners.push(fn),
			removeListener: (fn) => {
				const i = discListeners.indexOf(fn);
				if (i >= 0) discListeners.splice(i, 1);
			},
		},
		postMessage: (msg: unknown) => {
			const m = msg as {
				t?: string;
				id?: string | number;
				http?: string;
				path?: string;
				body?: { kind?: string; text?: string };
			};
			if (m.t === "hello") {
				queueMicrotask(() => {
					for (const fn of msgListeners) {
						fn({ t: "hello", id: m.id, version: "0.9.0", proto: 1 });
					}
				});
				return;
			}
			if (m.t === "req" && m.id !== undefined) {
				let parsedBody: unknown;
				if (m.body?.kind === "text" && typeof m.body.text === "string") {
					try {
						parsedBody = JSON.parse(m.body.text);
					} catch {
						parsedBody = m.body.text;
					}
				}
				const reply = handler({ http: m.http || "GET", path: m.path || "/", body: parsedBody });
				const payload = JSON.stringify(reply.data);
				const b64 = btoa(unescape(encodeURIComponent(payload)));
				queueMicrotask(() => {
					for (const fn of msgListeners) {
						fn({
							t: "res",
							id: m.id,
							status: reply.status,
							headers: { "content-type": "application/json" },
							n: 1,
						});
						fn({ t: "rc", id: m.id, seq: 0, data: b64 });
					}
				});
			}
		},
		disconnect: () => {
			for (const fn of discListeners) fn();
		},
	};
}

describe("pdf_metadata helpers", () => {
	test("extractUrlIdentifiers parses arXiv and DOI PDF URLs", () => {
		expect(extractUrlIdentifiers("https://arxiv.org/pdf/2301.12345v2.pdf")).toEqual([
			{ kind: "arxiv", id: "2301.12345v2", raw: "2301.12345v2" },
		]);
		expect(extractUrlIdentifiers("https://arxiv.org/pdf/2402.00001")).toEqual([
			{ kind: "arxiv", id: "2402.00001", raw: "2402.00001" },
		]);
		expect(
			extractUrlIdentifiers("https://onlinelibrary.wiley.com/doi/pdfdirect/10.1002/abc.1234"),
		).toEqual([{ kind: "doi", id: "10.1002/abc.1234", raw: "10.1002/abc.1234" }]);
	});

	test("cleanPdfTitleFromUrl strips .pdf and normalizes separators", () => {
		expect(cleanPdfTitleFromUrl("https://example.org/files/Neural_Scaling_Laws.pdf")).toBe(
			"Neural Scaling Laws",
		);
		expect(cleanPdfTitleFromUrl("https://example.org/download", "document.pdf")).toBe(
			"PDF Document",
		);
	});

	test("lookupMetadataForPdfHints resolves DOI via Crossref into full journalArticle metadata", async () => {
		const fakeFetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url.startsWith("https://api.crossref.org/works/10.1016")) {
				return jsonResponse({
					message: {
						type: "journal-article",
						title: ["Diagnostic Foundation Models in Radiology"],
						author: [{ given: "Amina", family: "Patel" }],
						"container-title": ["The Lancet Digital Health"],
						"published-print": { "date-parts": [[2025, 3, 14]] },
						volume: "7",
						issue: "3",
						page: "e120-e131",
						DOI: "10.1016/s2589-7500(25)00012-3",
					},
				});
			}
			return new Response("not found", { status: 404 });
		}) as typeof fetch;

		const resolved = await lookupMetadataForPdfHints(
			{
				identifiers: [{ kind: "doi", id: "10.1016/s2589-7500(25)00012-3" }],
				titleGuess: "Diagnostic Foundation Models in Radiology",
			},
			"https://journal.example.org/download/12345",
			fakeFetch,
		);
		expect(resolved).toMatchObject({
			itemType: "journalArticle",
			title: "Diagnostic Foundation Models in Radiology",
			publicationTitle: "The Lancet Digital Health",
			date: "2025-03-14",
			volume: "7",
			issue: "3",
			pages: "e120-e131",
			DOI: "10.1016/s2589-7500(25)00012-3",
			creators: [{ creatorType: "author", firstName: "Amina", lastName: "Patel" }],
		});
	});
});

describe("ZincTransport.saveDirectPdf — direct PDF auto-attach and metadata retrieval", () => {
	const browserSettings: ExtensionSettings = {
		...DEFAULT_SETTINGS,
		mode: "browser",
	};

	test("Browser-only mode uploads PDF, inspects text via WASM, enriches via Crossref, and attaches under journalArticle (never webpage)", async () => {
		const calls: Array<{ http: string; path: string; body: unknown }> = [];
		const port = makeFakeBrowserPort((req) => {
			calls.push(req);
			if (req.http === "POST" && req.path === "/api/add/file") {
				return { status: 201, data: { data: { key: "ATT_PDF1" } } };
			}
			if (req.http === "POST" && req.path === "/api/add/inspect-pdf") {
				return {
					status: 200,
					data: {
						attachmentKey: "ATT_PDF1",
						identifiers: [{ kind: "doi", id: "10.1038/s41591-025-0001-x", raw: "10.1038/s41591-025-0001-x" }],
						titleGuess: "Clinical Transformers at Scale",
						textLen: 4200,
					},
				};
			}
			if (req.http === "POST" && req.path === "/api/add/create-parent") {
				return {
					status: 201,
					data: { parentKey: "PAR_ART1", parent: { data: { key: "PAR_ART1" } } },
				};
			}
			if (req.http === "PATCH" && req.path === "/api/items/PAR_ART1") {
				return { status: 200, data: { ok: true } };
			}
			if (req.http === "POST" && req.path === "/api/items/PAR_ART1/tags") {
				return { status: 200, data: { ok: true } };
			}
			return { status: 404, data: { error: "not found" } };
		});

		const fakeFetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url.includes("api.crossref.org/works/10.1038")) {
				return jsonResponse({
					message: {
						type: "journal-article",
						title: ["Clinical Transformers at Scale"],
						author: [{ given: "Elena", family: "Vance" }],
						"container-title": ["Nature Medicine"],
						issued: { "date-parts": [[2025, 6]] },
						DOI: "10.1038/s41591-025-0001-x",
					},
				});
			}
			return new Response("not found", { status: 404 });
		}) as typeof fetch;

		const transport = new ZincTransport({
			fetch: fakeFetch,
			ensureBrowserDb: async () => {},
			connectBrowserDb: () => port,
		});

		const result = await transport.saveDirectPdf(
			browserSettings,
			{
				url: "https://media.nature.com/full/s41591-025-0001-x.pdf",
				filename: "s41591-025-0001-x.pdf",
				dataBase64: btoa("%PDF-1.7\n1 0 obj\n"),
			},
			{ collectionKey: "COL1", tags: ["clinical"] },
		);

		expect(result).toMatchObject({
			ok: true,
			key: "PAR_ART1",
			title: "Clinical Transformers at Scale",
			itemType: "journalArticle",
			mode: "browser",
			pdfAttached: true,
			pdfAttachmentKey: "ATT_PDF1",
		});

		const patchCall = calls.find((c) => c.http === "PATCH" && c.path === "/api/items/PAR_ART1");
		expect(patchCall?.body).toMatchObject({
			data: {
				itemType: "journalArticle",
				title: "Clinical Transformers at Scale",
				publicationTitle: "Nature Medicine",
				DOI: "10.1038/s41591-025-0001-x",
			},
		});
	});

	test("Browser-only mode falls back to document (not webpage) with clean title when PDF has no scholarly match", async () => {
		const calls: Array<{ http: string; path: string; body: unknown }> = [];
		const port = makeFakeBrowserPort((req) => {
			calls.push(req);
			if (req.http === "POST" && req.path === "/api/add/file") {
				return { status: 201, data: { data: { key: "ATT_HANDOUT" } } };
			}
			if (req.http === "POST" && req.path === "/api/add/inspect-pdf") {
				return {
					status: 200,
					data: { attachmentKey: "ATT_HANDOUT", identifiers: [], titleGuess: "", textLen: 0 },
				};
			}
			if (req.http === "POST" && req.path === "/api/add/create-parent") {
				return { status: 201, data: { parentKey: "PAR_DOC1" } };
			}
			if (req.http === "PATCH" && req.path === "/api/items/PAR_DOC1") {
				return { status: 200, data: { ok: true } };
			}
			return { status: 404, data: { error: "not found" } };
		});

		const transport = new ZincTransport({
			fetch: (async () => new Response("not found", { status: 404 })) as typeof fetch,
			ensureBrowserDb: async () => {},
			connectBrowserDb: () => port,
		});

		const result = await transport.saveDirectPdf(browserSettings, {
			url: "https://hospital.example.org/protocols/Sepsis_Guideline_2026.pdf",
			filename: "Sepsis_Guideline_2026.pdf",
			dataBase64: btoa("%PDF-1.7\n"),
		});

		expect(result).toMatchObject({
			ok: true,
			key: "PAR_DOC1",
			title: "Sepsis Guideline 2026",
			itemType: "document",
			pdfAttached: true,
			pdfAttachmentKey: "ATT_HANDOUT",
		});
		const createParent = calls.find((c) => c.path === "/api/add/create-parent");
		expect(createParent?.body).toMatchObject({
			itemKey: "ATT_HANDOUT",
			itemType: "document",
			title: "Sepsis Guideline 2026",
		});
	});

	test("extractHintsFromPdfBytes reads XMP DOI & title and resolves arXiv via CORS-safe OpenAlex", async () => {
		const fakePdf = new TextEncoder().encode(
			"%PDF-1.7\n<x:xmpmeta><prism:doi>10.1056/NEJMoa2026001</prism:doi>" +
				"<dc:title><rdf:Alt><rdf:li>Transplant Outcomes Trial</rdf:li></rdf:Alt></dc:title></x:xmpmeta>",
		);
		const hints = extractHintsFromPdfBytes(fakePdf);
		expect(hints.identifiers?.some((i) => i.kind === "doi" && i.id === "10.1056/NEJMoa2026001")).toBe(true);
		expect(hints.titleGuess).toBe("Transplant Outcomes Trial");

		const seenUrls: string[] = [];
		const openAlexFetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			seenUrls.push(url);
			if (url.includes("api.openalex.org/works/https://doi.org/10.48550%2FarXiv.1706.03762")) {
				return new Response(
					JSON.stringify({
						display_name: "Attention Is All You Need",
						type: "preprint",
						publication_date: "2017-06-12",
						doi: "https://doi.org/10.48550/arXiv.1706.03762",
						authorships: [{ author: { display_name: "Ashish Vaswani" } }],
					}),
					{ status: 200, headers: { "Content-Type": "application/json" } },
				);
			}
			return new Response("not found", { status: 404 });
		}) as typeof fetch;

		const meta = await lookupMetadataForPdfHints(
			null,
			"https://arxiv.org/pdf/1706.03762v7.pdf",
			openAlexFetch,
		);
		expect(meta?.title).toBe("Attention Is All You Need");
		expect(meta?.itemType).toBe("preprint");
		expect(seenUrls[0]).toContain("api.openalex.org/works/https://doi.org/10.48550%2FarXiv.1706.03762");
	});

	test("retrieveMetadataForAttachments & saveIdentifierWithBrowserFallback work even when backend inspect-pdf returns 404 and /api/add/identifier returns 501", async () => {
		const calls: Array<{ http: string; path: string; body: unknown }> = [];
		const pdfPayload = "%PDF-1.7\n<prism:doi>10.1038/s41591-025-9999-z</prism:doi>\n%%EOF";
		const port = makeFakeBrowserPort((req) => {
			calls.push(req);
			if (req.http === "POST" && req.path === "/api/add/inspect-pdf") {
				return { status: 404, data: { error: "not found" } };
			}
			if (req.http === "GET" && req.path === "/api/attachments/ATT_STANDALONE/file") {
				return { status: 200, data: pdfPayload };
			}
			if (req.http === "POST" && req.path === "/api/add/create-parent") {
				return { status: 201, data: { parentKey: "PAR_RETR1" } };
			}
			if (req.http === "PATCH" && req.path === "/api/items/PAR_RETR1") {
				return { status: 200, data: { ok: true } };
			}
			if (req.http === "POST" && req.path === "/api/add/identifier") {
				return {
					status: 501,
					data: { error: "Identifier lookup requires Zinc Desktop or online access" },
				};
			}
			if (req.http === "POST" && req.path === "/api/items") {
				return { status: 201, data: { data: { key: "ID_ITEM1" } } };
			}
			return { status: 404, data: { error: "not found" } };
		});

		const mockFetch = (async (input: string | URL | Request) => {
			const url = typeof input === "string" ? input : input.toString();
			if (url.includes("api.crossref.org/works/10.1038%2Fs41591-025-9999-z")) {
				return new Response(
					JSON.stringify({
						message: {
							type: "journal-article",
							title: ["Liver Perfusion Biomarkers"],
							author: [{ given: "A.", family: "Borakati" }],
							DOI: "10.1038/s41591-025-9999-z",
						},
					}),
					{ status: 200, headers: { "Content-Type": "application/json" } },
				);
			}
			return new Response("not found", { status: 404 });
		}) as typeof fetch;

		const transport = new ZincTransport({
			fetch: mockFetch,
			ensureBrowserDb: async () => {},
			connectBrowserDb: () => port,
		});

		const retrieved = await transport.retrieveMetadataForAttachments(browserSettings, ["ATT_STANDALONE"]);
		expect(retrieved).toMatchObject({
			ok: true,
			found: 1,
			failed: 0,
			parentKey: "PAR_RETR1",
			title: "Liver Perfusion Biomarkers",
		});

		const added = await transport.saveIdentifierWithBrowserFallback(
			browserSettings,
			"10.1038/s41591-025-9999-z",
		);
		expect(added).toMatchObject({
			ok: true,
			key: "ID_ITEM1",
			title: "Liver Perfusion Biomarkers",
			itemType: "journalArticle",
		});
	});

	test("retrieveMetadataForParentFromPdf falls back to Native Host when older Desktop returns 403 forbidden origin on PATCH", async () => {
		const nativeCalls: Array<{ http: string; path: string; body: unknown }> = [];
		const nativePort = makeFakeBrowserPort((req) => {
			nativeCalls.push(req);
			if (req.http === "PATCH" && req.path === "/api/items/PAR_UNTITLED") {
				return { status: 200, data: { ok: true } };
			}
			return { status: 404, data: { error: "not found" } };
		});

		const mockFetch = (async (input: string | URL | Request, init?: RequestInit) => {
			const url = typeof input === "string" ? input : input.toString();
			const method = (init?.method ?? "GET").toUpperCase();
			if (url.endsWith("/api/health")) {
				return new Response(JSON.stringify({ ok: true, version: "0.1.0" }), { status: 200 });
			}
			if (url.endsWith("/api/add/inspect-pdf")) {
				return new Response(
					JSON.stringify({
						attachmentKey: "ATT_CHILD",
						identifiers: [{ kind: "doi", id: "10.1038/s41591-025-9999-z" }],
						titleGuess: "",
					}),
					{ status: 200 },
				);
			}
			if (method === "PATCH" && url.includes("/api/items/PAR_UNTITLED")) {
				return new Response(JSON.stringify({ error: "forbidden origin" }), { status: 403 });
			}
			if (url.includes("api.crossref.org/works/10.1038%2Fs41591-025-9999-z")) {
				return new Response(
					JSON.stringify({
						message: {
							type: "journal-article",
							title: ["Liver Perfusion Biomarkers"],
							DOI: "10.1038/s41591-025-9999-z",
						},
					}),
					{ status: 200, headers: { "Content-Type": "application/json" } },
				);
			}
			return new Response("not found", { status: 404 });
		}) as typeof fetch;

		const transport = new ZincTransport({
			fetch: mockFetch,
			connectNative: () => nativePort,
		});

		const res = await transport.retrieveMetadataForParentFromPdf(
			{ ...DEFAULT_SETTINGS, mode: "auto" },
			"PAR_UNTITLED",
			"ATT_CHILD",
		);
		expect(res).toMatchObject({
			ok: true,
			found: 1,
			failed: 0,
			parentKey: "PAR_UNTITLED",
			title: "Liver Perfusion Biomarkers",
		});
		expect(nativeCalls.some((c) => c.http === "PATCH" && c.path === "/api/items/PAR_UNTITLED")).toBe(true);
	});
});
