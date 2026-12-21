// Citation formatting for the word-processor add-ins, done by Zinc itself: the sidebar sends a document's citations to the
// app's document API (POST /api/cite/document*, gpui-rs/crates/zn-services/src/cite_document_api.rs) and writes back what
// the app's citation engine (citeproc-js, or citeproc-rs) returns. Nothing is formatted in the page.
//
// The app keeps one engine per document (a "session", Zotero's word-processor model): a refresh after a small edit sends
// only the inserted or edited citation (update) or the deleted ones (remove), and the app answers with every citation
// whose text changed with it (renumbering, ibid., disambiguation). Anything else re-opens the document, which reuses the
// app's parsed style. A session the app no longer has (evicted, app restarted) answers 409, and the whole document is
// sent again.
//
// How a request reaches the app is the host's business (CiteTransport): the Word COM add-in forwards it from C#
// (no cross-origin request from the WebView2 page), the Office.js add-in calls the app's HTTP API, and the website demo
// and the tests use an in-page stand-in (local-cite.ts).
import { type CslItem, type Run, htmlToRuns, runsToPlain, runsToRtf } from "./fields";

/** One request to the app's document API: action "" (open), "update", "remove", "bibliography", "close" or "style". */
export type CiteTransport = (action: string, body: Record<string, unknown>) => Promise<{ status: number; body: any }>;

/** The document API of a Zinc at `base` (e.g. http://127.0.0.1:23120) over HTTP. */
export function httpCiteTransport(
	base: string,
	fetchImpl: (input: string, init?: RequestInit) => Promise<Response> = (i, init) => globalThis.fetch(i, init),
): CiteTransport {
	return async (action, body) => {
		let res: Response;
		try {
			res = await fetchImpl(`${base.replace(/\/+$/, "")}/api/cite/document${action ? `/${action}` : ""}`, {
				method: "POST",
				headers: { "Content-Type": "application/json" },
				body: JSON.stringify(body),
			});
		} catch (e) {
			throw new Error(`Cannot reach Zinc at ${base}: start Zinc to format citations.`, { cause: e });
		}
		const text = await res.text();
		let parsed: unknown = text;
		try {
			parsed = text ? JSON.parse(text) : null;
		} catch {
			// a plain-text error body
		}
		return { status: res.status, body: parsed };
	};
}

/** Which of the app's engines formats: citeproc-js (Zotero's own engine) or citeproc-rs. */
export type CiteEngineName = "citeproc-js" | "citeproc-rs";
/** No engine named: the app formats with the engine chosen in its settings (citeproc-rs unless changed there). */
export const DEFAULT_CITE_ENGINE: CiteEngineName | undefined = undefined;

export interface ResolvedStyle {
	xclass: "note" | "in-text";
	title: string;
	hasBibliography: boolean;
	numbered: boolean;
	defaultLocale?: string;
}

export interface DocCitationItem {
	id: string; // CSL id of the item (library key, or an embedded-item id)
	locator?: string;
	label?: string;
	prefix?: string;
	suffix?: string;
	"suppress-author"?: boolean;
	"author-only"?: boolean;
}
export interface DocCitation {
	citationID: string;
	noteIndex: number;
	items: DocCitationItem[];
	/** keep the items in the order given instead of the style's sort order (Zotero's properties.unsorted) */
	unsorted?: boolean;
}
export interface CitationOut {
	runs: Run[];
	plain: string;
	rtf: string;
}
/** One bibliography entry as the engine produced it (one item, or several for a collapsed entry). */
export interface BibEntry {
	/** CSL ids of the item(s) in the entry */
	ids: string[];
	/** what the entry shows: custom text when set, else the style's formatting */
	runs: Run[];
	/** the style's own formatting of the entry */
	defaultRuns: Run[];
	/** left out of the bibliography (the "exclude" choice of the bibliography editor) */
	omitted: boolean;
	/** shows custom text (the bibliography editor's "edit entry") */
	custom: boolean;
}
/** Bibliography editor state of a document: what to leave out and what text to replace. */
export interface BibliographyEdits {
	/** CSL ids left out of the bibliography */
	omitted?: Iterable<string>;
	/** CSL id -> replacement text */
	custom?: Map<string, Run[]>;
}
/**
 * The paragraph format Zotero gives a document's "Bibliography" style, in twips (1/20 pt), exactly as Zotero computes it
 * (Zotero.Cite.getBibliographyFormatParameters) and applies it once per document (bibliographyStyleHasBeenSet).
 */
export interface BibliographyStyleFormat {
	firstLineIndent: number;
	indent: number;
	lineSpacing: number;
	entrySpacing: number;
	tabStops: number[];
}
export interface BibliographyOut {
	runs: Run[]; // entries separated by "\r"
	entries: string[]; // plain text per entry
	/** every entry the engine made, in order, including omitted ones (for the bibliography editor) */
	all: BibEntry[];
	hanging: boolean;
	secondFieldAlign: boolean;
	entrySpacing: number;
	styleFormat: BibliographyStyleFormat;
}
export interface FormatResult {
	citations: Map<string, CitationOut>;
	bibliography: BibliographyOut | null;
	/**
	 * Engine citation IDs whose formatted text or note index changed (or that were inserted/edited) in an incremental
	 * session update; `null` when a full pass ran (new/evicted session, library item data or uncited list changed,
	 * citations reordered, or many edits) so the caller must inspect every citation.
	 */
	changedIds?: Set<string> | null;
	/**
	 * Whether the formatted bibliography runs differ from the previous pass of this session; `undefined` on the first
	 * bibliography pass of a session (caller compares against the field's visible text in Word).
	 */
	bibChanged?: boolean;
}

/** What the app answers for a formatted document (the parts used here). */
interface DocAnswer {
	changes?: { index: number; id: string; text: string }[];
	removed?: string[];
	citations?: string[];
	bibliography?: string;
	/** `trailing`: the spaces the engine's own plain-text output ends the entry with (the HTML cannot tell them from layout whitespace) */
	bibliographyDetail?: { entries: { ids: string[]; html: string; trailing?: string }[]; params: Record<string, unknown> } | null;
	engine?: string;
}

/** 409 from the app: the document's session is gone or out of step, send the whole document again. */
class SessionLost extends Error {}

/** The kept state of one document session, as of the last answer. */
interface DocSession {
	order: string[];
	sig: Map<string, string>;
	noteOf: Map<string, number>;
	itemSig: Map<string, string>;
	uncited: string;
	texts: Map<string, string>;
	/** Cached CitationOut per engine citation ID, invalidated only when its HTML changes. */
	outs: Map<string, CitationOut>;
	/** Cached raw bibliography response from the server while citations/items/uncited are unchanged. */
	lastBibAnswer?: Pick<DocAnswer, "bibliography" | "bibliographyDetail">;
	/** Serialized bibliography runs (after edits) from the previous formatDocument pass. */
	lastBibSig?: string;
}

/** citeproc's bibliography parameters -> Zotero's Bibliography style format (port of getBibliographyFormatParameters). */
export function bibliographyStyleFormat(params: Record<string, unknown>): BibliographyStyleFormat {
	const num = (v: unknown, d: number) =>
		typeof v === "number" && Number.isFinite(v) ? v : Number.isFinite(Number(v)) && v !== null && v !== "" ? Number(v) : d;
	const f: BibliographyStyleFormat = {
		tabStops: [],
		indent: 0,
		firstLineIndent: 0,
		lineSpacing: 240 * num(params.linespacing, 1),
		entrySpacing: 240 * num(params.entryspacing, 1),
	};
	if (params.hangingindent) {
		f.indent = 720; // 720 twips = 0.5 in
		f.firstLineIndent = -720;
	} else if (params["second-field-align"]) {
		// Zotero: "works for first fields that look like [1] and 1."
		const alignAt = 24 + num(params.maxoffset, 0) * 120;
		f.firstLineIndent = -alignAt;
		if (params["second-field-align"] === "margin") f.tabStops = [0];
		else {
			f.indent = alignAt;
			f.tabStops = [alignAt];
		}
	}
	return f;
}

/** Entries as the engine gave them -> what the add-in writes, with the bibliography editor's edits applied. */
export function buildBibliography(
	rawEntries: { ids: string[]; html: string; trailing?: string }[],
	params: Record<string, unknown>,
	edits: BibliographyEdits = {},
): BibliographyOut {
	const omitted = new Set([...(edits.omitted ?? [])].map(String));
	const runs: Run[] = [];
	const plain: string[] = [];
	const all: BibEntry[] = [];
	for (const { ids, html, trailing } of rawEntries) {
		const defaultRuns = htmlToRuns(html, trailing);
		const strIds = ids.map(String);
		// like Zotero: a custom text only applies to an entry of a single item
		const customRuns = strIds.length === 1 ? edits.custom?.get(strIds[0]!) : undefined;
		const isOmitted = strIds.length > 0 && strIds.every((id) => omitted.has(id));
		all.push({ ids: strIds, runs: customRuns ?? defaultRuns, defaultRuns, omitted: isOmitted, custom: !!customRuns });
	}
	for (const en of all) {
		if (en.omitted) continue;
		if (runs.length) runs.push({ t: "\r" });
		runs.push(...en.runs);
		plain.push(runsToPlain(en.runs));
	}
	return {
		runs: mergeRuns(runs),
		entries: plain,
		all,
		hanging: !!params.hangingindent,
		secondFieldAlign: !!params["second-field-align"],
		entrySpacing: Number(params.entryspacing ?? 1),
		styleFormat: bibliographyStyleFormat(params),
	};
}

function mergeRuns(runs: Run[]): Run[] {
	const out: Run[] = [];
	for (const r of runs) {
		const l = out[out.length - 1];
		if (l && l.i === r.i && l.b === r.b && l.sup === r.sup && l.sub === r.sub && l.sc === r.sc && l.uld === r.uld) l.t += r.t;
		else out.push({ ...r });
	}
	return out;
}

function citationOut(html: string): CitationOut {
	const runs = htmlToRuns(html);
	return { runs, plain: runsToPlain(runs), rtf: runsToRtf(runs) };
}

function citationSig(c: DocCitation): string {
	return JSON.stringify([!!c.unsorted, c.items]);
}

/** A cluster as the app's API takes it. */
function cluster(c: DocCitation) {
	const out: Record<string, unknown> = { id: c.citationID, items: c.items, noteIndex: c.noteIndex };
	if (c.unsorted) out.unsorted = true;
	return out;
}

const LOCALE_RE = /^[a-z]{2,3}(-[A-Z0-9]{2,4})?$/;

/** Formats documents with one style and locale, through the app. One formatter serves every document of a sidebar. */
export class AppFormatter {
	private sessions = new Map<string, DocSession>();

	private constructor(
		private readonly send: CiteTransport,
		/** the style as the app knows it: its id, or the CSL XML when the app does not have it */
		private readonly styleRef: string,
		readonly style: ResolvedStyle,
		/** the locale asked for ("" = the style's default) */
		readonly locale: string,
		/** the locale the app runs the style with */
		readonly lang: string,
		/** undefined: the engine chosen in the app's settings */
		readonly engine: CiteEngineName | undefined,
	) {}

	/**
	 * Ask the app about the style. A style the app does not have is sent as XML (styleXml, the host's copy: the document's
	 * style may be one only the add-in knows), as Zotero would format a document with a style installed in it.
	 */
	static async create(
		send: CiteTransport,
		styleId: string,
		locale = "",
		opts: { engine?: CiteEngineName; styleXml?: (id: string) => Promise<string> } = {},
	): Promise<AppFormatter> {
		if (locale && !LOCALE_RE.test(locale)) throw new Error(`invalid locale: ${locale}`);
		let ref = styleId;
		let res = await send("style", { style: ref, ...(locale ? { locale } : {}) });
		if (res.status === 404 && opts.styleXml) {
			ref = await opts.styleXml(styleId);
			res = await send("style", { style: ref, ...(locale ? { locale } : {}) });
		}
		if (res.status !== 200) throw new Error(errorText(res, `the citation style "${styleId}" could not be loaded`));
		const b = res.body ?? {};
		const style: ResolvedStyle = {
			xclass: b.class === "note" ? "note" : "in-text",
			title: String(b.title ?? styleId),
			hasBibliography: b.hasBibliography !== false,
			numbered: !!b.numbered,
			...(b.defaultLocale ? { defaultLocale: String(b.defaultLocale) } : {}),
		};
		return new AppFormatter(send, ref, style, locale, String(b.locale ?? (locale || "en-US")), opts.engine ?? DEFAULT_CITE_ENGINE);
	}

	/** The fields every request of a session carries (the app keys its sessions by them). */
	private key(docId: string): Record<string, unknown> {
		return { docId, style: this.styleRef, ...(this.locale ? { locale: this.locale } : {}), format: "html" };
	}

	/**
	 * Format citations in document order, then the bibliography of everything cited plus `uncited`. items: CSL item by CSL
	 * id; a citation item whose id is missing from `items` is skipped (and a citation left with none is not formatted).
	 * `docId` names the document: its session is kept in the app, so the next call for it sends only what changed.
	 */
	async formatDocument(
		docId: string,
		citations: DocCitation[],
		items: Map<string, CslItem>,
		uncited: string[] = [],
		wantBibliography = true,
		edits: BibliographyEdits = {},
	): Promise<FormatResult> {
		const cits = citations
			.map((c) => ({ ...c, items: c.items.filter((i) => items.has(i.id)) }))
			.filter((c) => c.items.length > 0);
		const want = wantBibliography && this.style.hasBibliography;
		const unc = uncited.filter((id) => items.has(id));
		let answer: DocAnswer | null = null;
		let changedIds: Set<string> | null = null;
		const kept = this.sessions.get(docId);
		// remember the previous bibliography signature even if update() falls back to open()
		const prevBibSig = kept?.lastBibSig;
		if (kept) {
			try {
				const upd = await this.update(docId, kept, cits, items, unc, want);
				if (upd) {
					answer = upd.answer;
					changedIds = upd.changedIds;
				}
			} catch (e) {
				if (!(e instanceof SessionLost)) throw e;
				answer = null;
			}
		}
		if (!answer) {
			answer = await this.open(docId, cits, items, unc, want);
			changedIds = null;
		}
		const st = this.sessions.get(docId)!;
		const out = new Map<string, CitationOut>();
		for (const c of cits) {
			let co = st.outs.get(c.citationID);
			if (!co) {
				const html = st.texts.get(c.citationID);
				if (html !== undefined) {
					co = citationOut(html);
					st.outs.set(c.citationID, co);
				}
			}
			if (co) out.set(c.citationID, co);
		}
		let bibliography: BibliographyOut | null = null;
		let bibChanged: boolean | undefined;
		if (want) {
			const detail = answer.bibliographyDetail;
			if (detail) bibliography = buildBibliography(detail.entries ?? [], detail.params ?? {}, edits);
			else if (answer.bibliography) bibliography = buildBibliography([{ ids: [], html: answer.bibliography }], {}, edits);
			else bibliography = buildBibliography([], {}, edits);
			const nextBibSig = JSON.stringify(bibliography.runs);
			st.lastBibSig = nextBibSig;
			if (prevBibSig !== undefined) bibChanged = nextBibSig !== prevBibSig;
		} else if (prevBibSig !== undefined && st.lastBibSig === undefined) {
			st.lastBibSig = prevBibSig;
		}
		return { citations: out, bibliography, changedIds, bibChanged };
	}

	/** One-off formatting (previews, the popup): on a document of its own, so the app's parsed style is reused. */
	format(
		citations: DocCitation[],
		items: Map<string, CslItem>,
		uncited: string[] = [],
		wantBibliography = true,
		edits: BibliographyEdits = {},
	): Promise<FormatResult> {
		this.sessions.delete(ONE_OFF_DOC); // always the whole of it: nothing is incremental about a preview
		return this.formatDocument(ONE_OFF_DOC, citations, items, uncited, wantBibliography, edits);
	}

	/**
	 * Make sure the app is running and still has this document's session, so that the next format is a small request. A
	 * session the app no longer has is forgotten here, and the next format sends the whole document.
	 */
	async ensureSession(docId: string): Promise<void> {
		const res = this.sessions.has(docId)
			? await this.send("bibliography", this.key(docId))
			: await this.send("style", { style: this.styleRef, ...(this.locale ? { locale: this.locale } : {}) });
		if (res.status === 409) this.sessions.delete(docId);
	}

	/** Forget a document's session here and in the app. */
	async close(docId: string): Promise<void> {
		if (!this.sessions.delete(docId)) return;
		await this.send("close", this.key(docId)).catch(() => undefined);
	}

	/** The whole document to the app (a new session, or a fresh start of the old one). */
	private async open(
		docId: string,
		cits: DocCitation[],
		items: Map<string, CslItem>,
		uncited: string[],
		want: boolean,
	): Promise<DocAnswer> {
		this.sessions.delete(docId);
		const res = await this.send("", {
			...this.key(docId),
			engine: this.engine,
			items: [...items.values()],
			clusters: cits.map(cluster),
			uncited,
			wantBibliography: want,
		});
		if (res.status !== 200) throw new Error(errorText(res, "Zinc could not format the citations"));
		const a = res.body as DocAnswer;
		const texts = new Map<string, string>();
		cits.forEach((c, i) => texts.set(c.citationID, a.citations?.[i] ?? ""));
		this.sessions.set(docId, {
			order: cits.map((c) => c.citationID),
			sig: new Map(cits.map((c) => [c.citationID, citationSig(c)])),
			noteOf: new Map(cits.map((c) => [c.citationID, c.noteIndex])),
			itemSig: itemSigs(items),
			uncited: JSON.stringify(uncited),
			texts,
			outs: new Map(),
			...(want ? { lastBibAnswer: { bibliography: a.bibliography, bibliographyDetail: a.bibliographyDetail } } : {}),
		});
		return a;
	}

	/**
	 * The incremental step: only inserted, edited and deleted citations go to the app. Returns null when this is not a small
	 * edit (item data or uncited items changed, citations moved, many changes): the caller re-opens the document.
	 */
	private async update(
		docId: string,
		st: DocSession,
		cits: DocCitation[],
		items: Map<string, CslItem>,
		uncited: string[],
		want: boolean,
	): Promise<{ answer: DocAnswer; changedIds: Set<string> } | null> {
		const itemSig = itemSigs(items);
		for (const [id, s] of itemSig) if (st.itemSig.has(id) && st.itemSig.get(id) !== s) return null;
		if (JSON.stringify(uncited) !== st.uncited) return null;
		if (cits.length === 0) return null;
		const ids = cits.map((c) => c.citationID);
		if (new Set(ids).size !== ids.length) return null;
		const now = new Set(ids);
		const known = new Set(st.order);
		const common = ids.filter((id) => known.has(id));
		const before = st.order.filter((id) => now.has(id));
		if (common.length !== before.length || common.some((id, i) => id !== before[i])) return null; // moved
		const todo = cits.filter((c) => !known.has(c.citationID) || st.sig.get(c.citationID) !== citationSig(c));
		const deleted = st.order.filter((id) => !now.has(id));
		// a footnote inserted or deleted before others renumbers them: the app handles that as a context change
		const renumbered = cits.filter((c) => known.has(c.citationID) && st.noteOf.get(c.citationID) !== c.noteIndex);
		const changes = todo.length + deleted.length;
		if (changes > Math.max(5, Math.floor(cits.length / 4))) return null;

		const ctx = (list: DocCitation[]) => list.map((c) => [c.citationID, c.noteIndex] as [string, number]);
		const changedIds = new Set<string>();
		let last: DocAnswer | null = null;
		const apply = (a: DocAnswer): DocAnswer => {
			for (const ch of a.changes ?? []) {
				st.texts.set(ch.id, ch.text);
				st.outs.delete(ch.id);
				changedIds.add(ch.id);
			}
			for (const id of a.removed ?? []) {
				st.texts.delete(id);
				st.outs.delete(id);
			}
			return a;
		};
		if (todo.length === 0 && deleted.length === 0 && renumbered.length === 0) {
			if (!want) return { answer: {}, changedIds };
			if (st.lastBibAnswer) return { answer: st.lastBibAnswer, changedIds };
			const bib = await this.call("bibliography", this.key(docId));
			st.lastBibAnswer = { bibliography: bib.bibliography, bibliographyDetail: bib.bibliographyDetail };
			return { answer: bib, changedIds };
		}
		// note-index changes affect field codes (properties.noteIndex) even when formatted text stays the same
		for (const c of renumbered) changedIds.add(c.citationID);
		if (todo.length === 0) {
			// only deletions (and the renumbering they caused)
			last = apply(await this.call("remove", { ...this.key(docId), ids: deleted, order: ctx(cits), wantBibliography: want }));
		} else {
			for (const c of todo) changedIds.add(c.citationID);
			const pending = new Set(todo.filter((c) => !known.has(c.citationID)).map((c) => c.citationID));
			for (let k = 0; k < todo.length; k++) {
				const c = todo[k]!;
				const i = cits.indexOf(c);
				const pre = ctx(cits.slice(0, i));
				// citations still to insert are not in the app's session yet; deleted ones are left out of both lists, so the
				// first update removes them
				const post = ctx(cits.slice(i + 1).filter((x) => !pending.has(x.citationID)));
				const mine = new Map<string, CslItem>();
				for (const it of c.items) {
					const v = items.get(it.id);
					if (v) mine.set(it.id, v);
				}
				last = apply(
					await this.call("update", {
						...this.key(docId),
						cluster: cluster(c),
						pre,
						post,
						items: [...mine.values()],
						wantBibliography: want && k === todo.length - 1,
					}),
				);
				pending.delete(c.citationID);
			}
		}
		for (const id of deleted) {
			st.texts.delete(id);
			st.outs.delete(id);
		}
		st.order = ids;
		st.sig = new Map(cits.map((c) => [c.citationID, citationSig(c)]));
		st.noteOf = new Map(cits.map((c) => [c.citationID, c.noteIndex]));
		for (const [id, s] of itemSig) st.itemSig.set(id, s);
		st.lastBibAnswer = want && last ? { bibliography: last.bibliography, bibliographyDetail: last.bibliographyDetail } : undefined;
		return last ? { answer: last, changedIds } : null;
	}

	private async call(action: string, body: Record<string, unknown>): Promise<DocAnswer> {
		const res = await this.send(action, body);
		if (res.status === 409) throw new SessionLost();
		if (res.status !== 200) throw new Error(errorText(res, "Zinc could not format the citations"));
		return res.body as DocAnswer;
	}
}

/** The session the one-off formatting of a sidebar uses. */
const ONE_OFF_DOC = "~preview";

function itemSigs(items: Map<string, CslItem>): Map<string, string> {
	const out = new Map<string, string>();
	for (const [id, it] of items) out.set(id, JSON.stringify(it));
	return out;
}

function errorText(res: { status: number; body: any }, fallback: string): string {
	const e = res.body && typeof res.body === "object" ? res.body.error : typeof res.body === "string" ? res.body : "";
	return e ? `${fallback}: ${e}` : `${fallback} (HTTP ${res.status})`;
}
