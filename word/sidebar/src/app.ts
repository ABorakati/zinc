// Sidebar controller: library search, picking items, writing/refreshing Zotero-compatible fields in the active
// Word document through the add-in host. No DOM in here, so it runs unchanged under bun test against a mock host
// or against the harness that drives an invisible Word.
//
// Zotero-plugin features implemented here (all on top of the host's doc.* field operations):
//   - refresh with merging of adjacent citations (Citation.mergeCitation) and protection of hand-edited citation text
//     (properties.dontUpdate), custom citation text (properties.custom) and unsorted items (properties.unsorted);
//   - splitting a multi-item citation into one citation per item;
//   - the bibliography editor (omitted / custom entry text / uncited items, stored in the ZOTERO_BIBL field code);
//   - "Unlink citations" (fields -> plain text);
//   - document preferences: converting citations between inline / footnotes / endnotes when the style class or the note
//     type changes, and "Automatically update citations" off (a new or edited citation is formatted on its own only).
// Not implemented: storing citations as bookmarks (the fieldType pref is kept as is), journal abbreviations (the pref is kept).
import type { ZoteroItemData } from "../../shared/src/api-types";
import { parseQuery } from "../../shared/src/search";
import {
	AppFormatter,
	type CiteEngineName,
	type CiteTransport,
	type DocCitation,
	type DocCitationItem,
	type FormatResult,
	libraryItemToCsl,
} from "./csl";
import {
	type BibliographyData,
	type CitationData,
	type CitationItem,
	type CslItem,
	type DocPrefs,
	type ParsedField,
	type Run,
	CITATION_SCHEMA,
	LIST_KEPT_KEY,
	LIST_TEXT_KEY,
	buildBiblCode,
	listFingerprint,
	buildItemCode,
	buildPrefsXml,
	defaultPrefs,
	isDelayedFormatted,
	isHandEdited,
	itemUri,
	jsonEqual,
	keysOfCitationItem,
	markRunsDelayed,
	mergeCitationData,
	newCitationID,
	normFieldText,
	numericId,
	parseFieldCode,
	parsePrefsXml,
	prepareForEditing,
	richToRuns,
	runsToPlain,
	runsToRtf,
	splitCitationData,
	styleIdToUrl,
	styleUrlToId,
	uriToKey,
	wrapDelayedRtf,
} from "./fields";
import type { Host } from "./host";

// ---------------------------------------------------------------- shapes shared with the UI

export interface LibRow {
	key: string;
	title: string;
	creators: string;
	year: number | null;
	publication: string;
	itemType: string;
	doi: string;
}

export interface FieldInfo {
	story: "main" | "fn" | "en";
	idx: number;
	kind: "item" | "bibl";
	code: string;
	text: string;
	start: number;
	end: number;
	note?: number;
	/** The field code holds tracked changes of its own (an earlier rewrite made with Track Changes on): `code` is how it
	 * reads with them accepted, and the next refresh rewrites it untracked so the old JSON leaves the document. */
	tracked?: boolean;
	/** The field result holds tracked changes (or a bibliography holds tracked paragraph formatting to rebuild). */
	resultTracked?: boolean;
	/** Which text the field sits in (body, a table cell, a frame, one note), from a host whose story positions do not tell
	 * them apart (LibreOffice): fields of different containers never touch. Hosts that send none compare as equal. */
	container?: string;
}
export interface DocField extends FieldInfo {
	parsed: ParsedField;
}
type ItemField = DocField & { parsed: { kind: "item"; data: CitationData } };
/** Citations that touch each other: what Refresh folds into `first`, and what `first` then holds. */
interface MergeRun {
	first: ItemField;
	rest: ItemField[];
	data: CitationData;
}

/** One item in the "Add citation" tray. */
export interface Pick {
	key: string | null; // library key when the item is in the library
	cslId: string;
	csl: CslItem;
	uris: string[];
	inLibrary: boolean;
	title: string;
	creators: string;
	year: string;
	locator: string;
	label: string;
	prefix: string;
	suffix: string;
	suppressAuthor: boolean;
}

export interface CitedItemView {
	key: string | null;
	inLibrary: boolean;
	trashed: boolean;
	title: string;
	authors: string;
	year: string;
	journal: string;
	abstract: string;
	doi: string;
	itemType: string;
	locator: string;
	prefix: string;
	suffix: string;
}
export interface CitationView {
	ref: { story: string; idx: number };
	citationID: string;
	items: CitedItemView[];
	text: string;
}

export interface RefreshReport {
	citations: number;
	updated: number;
	bibliographies: number;
	missing: string[];
	style: string;
	/** which fields were rewritten (kind#index and why), for diagnostics */
	changed: string[];
	/** adjacent citations folded into the one before them */
	merged?: number;
	/** hand-edited citations left alone (their text is not rewritten) */
	kept?: number;
	/** citations a style or note-type change left in their footnote or endnote, because the note has other text */
	stayedInNotes?: number;
	/** Zotero fields whose code cannot be read: they take no part in numbering or the bibliography */
	unreadable?: UnreadableField[];
	/** true when a slow automatic update (>15 s) suggests offering to turn off automatic updates for this document */
	suggestDelayUpdates?: boolean;
	/** true when a reference list edited by hand was left as it is */
	listKept?: boolean;
}

/** A damaged field, as doc.select takes it. */
export interface UnreadableField {
	story: FieldInfo["story"];
	idx: number;
	kind: FieldInfo["kind"];
}

/** What formatting the planned document before an edit reported; the refresh inside the edit must still write it. */
interface Ahead {
	changedIds: Set<string> | null;
	bibChanged?: boolean;
}

/** A citation whose text in the document differs from what was last written there (the user typed into it). */
export interface ModifiedCitation {
	ref: { story: string; idx: number };
	citationID: string;
	/** what the add-in wrote */
	was: string;
	/** what the document shows now */
	now: string;
}

export type ModifiedChoice = "keep" | "overwrite";

/** Where and how insertCitation puts a new citation. */
export interface InsertOptions {
	/** where to insert instead of at the cursor (a position from the host's doc.locate; undefined: the cursor), asked when
	 * the field is about to be written: formatting comes first, and a position taken before it could be stale by then */
	at?: () => Promise<number | undefined>;
	/** the new field's citationID (default: a fresh one), so the caller can find the field again */
	citationID?: string;
}

export interface RefreshOptions {
	/** fold citations that touch each other into the first one (what Zotero does on Refresh). Default false. */
	merge?: boolean;
	/** hand-edited citations: keep the edit (flag it dontUpdate), overwrite it, or ask. Default "keep": never overwritten silently. */
	onModified?: ModifiedChoice | ((items: ModifiedCitation[]) => Promise<ModifiedChoice> | ModifiedChoice);
}

/** One entry of the bibliography editor. */
export interface BibEditorEntry {
	/** CSL id of the (first) item of the entry */
	cslId: string;
	/** item URIs as stored in the document, for the field code */
	uris: string[];
	title: string;
	/** what the bibliography shows for the entry now (custom text when set) */
	runs: Run[];
	/** the style's own formatting */
	defaultRuns: Run[];
	cited: boolean;
	/** in the "add uncited item" list of the bibliography field (and not cited in the text) */
	uncited: boolean;
	omitted: boolean;
	custom: boolean;
}

/** What the bibliography editor writes back into the ZOTERO_BIBL field code. Each list that is given replaces the stored one. */
export interface BibliographyChanges {
	/** URIs of the items left out of the bibliography */
	omitted?: string[][];
	/** URIs of the items listed although the text does not cite them */
	uncited?: string[][];
	/** replacement entry text (single-item entries only) */
	custom?: { uris: string[]; runs: Run[] }[];
}

/** Bibliography changes that make the field code say what the editor entries say (entries with no state to store are dropped). */
export function changesFromEntries(entries: BibEditorEntry[]): Required<BibliographyChanges> {
	return {
		omitted: entries.filter((e) => e.omitted).map((e) => e.uris),
		uncited: entries.filter((e) => e.uncited && !e.cited).map((e) => e.uris),
		custom: entries.filter((e) => e.custom).map((e) => ({ uris: e.uris, runs: e.runs })),
	};
}

export interface HostInfo {
	version: string;
	library: { dbPath: string; dbExists: boolean; items?: number; error?: string; dataDir: string };
	uri: { base: string; userId: string | null; source: string };
	settings: Record<string, any>;
	zn: { up: boolean; api: string; launcher: string; launcherExists: boolean };
	/** How this word processor stores citations, as Zotero's fieldType document preference names it (default "Field": Word). */
	fieldType?: string;
}

const DEFAULT_STYLE = "vancouver";

/** Notice written into the bibliography on the first delayed edit after the document was up to date (Zotero's wording). */
export const DELAYED_BIBLIOGRAPHY_NOTICE = "Bibliography is not up to date. Click Refresh in Zinc to update it.";

const LIST_QUESTION =
	"The reference list was edited by hand. Do you want to keep your changes?\n\nIf you keep them, the list gets no new references until you Refresh.";

/** Elapsed time (ms) for an automatic update before suggesting turning off automatic updates (Zotero: 15 s). */
export const DELAY_PROMPT_TIMEOUT_MS = 15_000;

// ---------------------------------------------------------------- helpers

/** The add-in's own "citeEngine" override ("citeproc-js" or "citeproc-rs"); anything else follows the app's setting. */
export function citeEngineSetting(settings: Record<string, unknown> | undefined): CiteEngineName | undefined {
	const v = settings?.citeEngine;
	return v === "citeproc-js" || v === "citeproc-rs" ? v : undefined;
}

export function authorsOf(csl: CslItem, max = 6): string {
	const list = (csl.author as { family?: string; given?: string; literal?: string }[] | undefined) ?? [];
	const names = list.map(
		(a) =>
			a.literal ??
			[
				a.family,
				(a.given ?? "")
					.split(/[\s.-]+/)
					.filter(Boolean)
					.map((g) => g[0])
					.join(""),
			]
				.filter(Boolean)
				.join(" "),
	);
	if (names.length > max) return names.slice(0, max).join(", ") + ", et al.";
	return names.join(", ");
}

const issuedYear = (csl: CslItem): string => {
	const issued = csl.issued as { "date-parts"?: number[][]; raw?: string; literal?: string } | undefined;
	const y = issued?.["date-parts"]?.[0]?.[0];
	if (y) return String(y);
	const m = /\d{4}/.exec(issued?.raw ?? issued?.literal ?? "");
	return m ? m[0] : "";
};

/** The CSL id resolveAll will give a cited item: its library key when the URI names one, else the embedded-copy hash. */
function guessCslId(ci: CitationItem): string {
	const k = keysOfCitationItem(ci)[0];
	return k ?? hashId((ci.uris ?? [])[0] ?? JSON.stringify(ci.itemData?.title ?? ci.id));
}

function hashId(s: string): string {
	let h = 5381;
	for (let i = 0; i < s.length; i++) h = ((h << 5) + h + s.charCodeAt(i)) >>> 0;
	return "emb" + h.toString(36);
}

/** Query text -> arguments for the add-in's library search (FTS5 over title/creators/abstract/publication/tags, DOI and year shortcuts). */
export function buildSearchArgs(q: string, limit = 30): { match?: string; doi?: string; year?: number; limit: number } {
	let text = q.trim();
	const doiM = /(?:doi:\s*|https?:\/\/(?:dx\.)?doi\.org\/)?(10\.\d{4,9}\/[^\s"<>]+)/i.exec(text);
	if (doiM && /^\s*(?:doi:\s*|https?:\/\/(?:dx\.)?doi\.org\/)?10\./i.test(text)) return { doi: doiM[1]!.replace(/[).,;]+$/, ""), limit };
	let year: number | undefined;
	const ym = /(?:^|\s)((?:19|20)\d{2})(?=\s|$)/.exec(text);
	if (ym) {
		year = Number(ym[1]);
		text = (text.slice(0, ym.index) + " " + text.slice(ym.index + ym[0].length)).trim();
	}
	const terms = parseQuery(text);
	if (terms.length === 0) return year ? { year, limit } : { limit };
	const typing = !/\s$/.test(q) && !q.trim().endsWith('"');
	const parts = terms.map((t, i) => `"${t.text}"${t.prefix || (typing && i === terms.length - 1) ? "*" : ""}`);
	const match = `{title creators abstract publication tags} : (${parts.join(" ")})`;
	return year ? { match, year, limit } : { match, limit };
}

// ---------------------------------------------------------------- the controller

export class App {
	info: HostInfo | null = null;
	private formatters = new Map<string, Promise<AppFormatter>>();
	/** Citations are formatted by Zinc: each request goes through the host to the app's document API. */
	readonly cite: CiteTransport;
	/** Which of the app's engines formats this sidebar's documents: an override (tests, or the "citeEngine" setting); otherwise the app's own setting. */
	engine: CiteEngineName | undefined;
	/** Names this sidebar's documents in the app's sessions (one app serves every Word window). */
	private readonly instance = Math.random().toString(36).slice(2, 10);
	/** Documents whose bibliography has already been marked out of date since the last full refresh, mapped to the post-edit field-count signature (or null when no bibliography/signature). */
	private delayedDirtyDocs = new Map<string, string | null>();
	/** Documents for which the slow-update prompt has already been shown in this session. */
	private delayPromptedDocs = new Set<string>();
	/** Clock used to time automatic updates for the slow-update prompt (tests may override). */
	now: () => number = () => Date.now();
	/** Threshold (ms) after which a slow automatic update offers to turn off automatic updates (tests may override). */
	delayPromptTimeoutMs: number = DELAY_PROMPT_TIMEOUT_MS;
	/** Optional UI callback fired when a slow automatic update suggests turning off automatic updates. */
	onSuggestDelayUpdates?: (docName: string) => void;
	/** Asks whether to keep a reference list the user edited (true) or replace it. "leave" skips prompting and keeps
	 * the list untouched (used by non-interactive agent tools); undefined asks the host (doc.ask) when supported. */
	askKeepList?: (() => boolean | Promise<boolean>) | "leave";
	/** Optional UI callback fired by every full format of the document with its damaged fields (none: an empty list). */
	onUnreadable?: (fields: UnreadableField[]) => void;
	/** Names the undo records of the edits, for a caller that names them itself (the agent tools: "Zinc: <tool>"). */
	undoName: string | undefined;

	constructor(readonly host: Host) {
		this.cite = (action, body) => host.call("cite.document", { action, body });
	}

	private docKey(st: DocState): string {
		return st.fullName ?? st.name ?? "document";
	}

	/** The name of a document's session in the app. */
	private sessionId(st: DocState): string {
		return `${this.instance}:${this.docKey(st)}`;
	}

	/** `light`: skip the probe of a running zotero-next app (the agent API never needs it). */
	async init(light = false): Promise<HostInfo> {
		this.info = await this.host.call<HostInfo>("host.info", light ? { light: true } : {});
		return this.info;
	}

	/** Whether Zinc is running (for "Find abstract"), asked after a light init: a closed port alone takes Windows most of a second. */
	async checkZinc(): Promise<void> {
		const zn = await this.host.call<HostInfo["zn"]>("zn.status");
		if (this.info) this.info.zn = zn;
	}

	get uriBase(): string {
		return this.info?.uri.base ?? "http://zotero.org/users/local/znlocal0";
	}

	/** Default style/locale for documents that have none yet. */
	get defaults(): { style: string; locale: string } {
		const s = this.info?.settings ?? {};
		return { style: s.style || DEFAULT_STYLE, locale: s.locale || "" };
	}

	async saveDefaults(style: string, locale: string): Promise<void> {
		await this.host.call("settings.set", { style, locale });
		if (this.info) this.info.settings = { ...this.info.settings, style, locale };
	}

	formatter(styleId: string, locale: string): Promise<AppFormatter> {
		const engine = this.engine ?? citeEngineSetting(this.info?.settings);
		const k = `${styleId}|${locale}|${engine ?? ""}`;
		let f = this.formatters.get(k);
		if (!f) {
			f = AppFormatter.create(this.cite, styleId, locale, {
				...(engine ? { engine } : {}),
				// a style the app does not have: the add-in's copy, sent as XML
				styleXml: async (id) => (await this.host.call<{ xml: string }>("style.xml", { id })).xml,
			});
			f.catch(() => this.formatters.delete(k));
			this.formatters.set(k, f);
		}
		return f;
	}

	// ---- library ---------------------------------------------------------------------------------------------

	search(q: string, limit = 30): Promise<LibRow[]> {
		return this.host.call("lib.search", buildSearchArgs(q, limit));
	}

	/** The item URI for a library item: groups/<id>/items/<key> for a group item, else the account (or local) URI base. */
	uriForItem(key: string, groupId?: number | null): string {
		return groupId ? itemUri(`http://zotero.org/groups/${groupId}`, key) : itemUri(this.uriBase, key);
	}

	async libraryItems(keys: string[]): Promise<Map<string, LibraryHit>> {
		const out = new Map<string, LibraryHit>();
		if (keys.length === 0) return out;
		const rows = await this.host.call<
			{ key: string; found: boolean; trashed?: boolean; itemKey?: string; data?: ZoteroItemData; groupId?: number | null }[]
		>("lib.items", { keys });
		for (const r of rows)
			if (r.found && r.data)
				out.set(r.key, {
					data: { ...r.data, key: r.itemKey ?? r.key },
					trashed: !!r.trashed,
					itemKey: r.itemKey ?? r.key,
					groupId: r.groupId ?? null,
				});
		return out;
	}

	/** A library item as an "Add citation" tray entry. */
	async pickFromKey(key: string): Promise<Pick | null> {
		const m = await this.libraryItems([key]);
		const it = m.get(key);
		if (!it) return null;
		const csl = libraryItemToCsl(it.data);
		return {
			key: it.itemKey,
			cslId: it.itemKey,
			csl,
			uris: [this.uriForItem(it.itemKey, it.groupId)],
			inLibrary: true,
			title: String(csl.title ?? ""),
			creators: authorsOf(csl, 3),
			year: issuedYear(csl),
			locator: "",
			label: "page",
			prefix: "",
			suffix: "",
			suppressAuthor: false,
		};
	}

	// ---- document --------------------------------------------------------------------------------------------

	/** trackingLocked: Track Changes is locked (Lock Tracking), so the add-in refuses every change to the citations */
	async docState(): Promise<DocState> {
		const s = await this.host.call<{
			hasDoc: boolean;
			name?: string;
			fullName?: string;
			prefsXml?: string | null;
			readOnly?: boolean;
			trackingLocked?: boolean;
		}>("doc.state");
		return {
			hasDoc: s.hasDoc,
			name: s.name,
			fullName: s.fullName,
			prefs: parsePrefsXml(s.prefsXml),
			prefsXml: s.prefsXml ?? null,
			readOnly: s.readOnly,
			trackingLocked: !!s.trackingLocked,
		};
	}

	/**
	 * Every Zotero field in document order. checkTracked (refreshes and edits) also asks Word about each field's tracked
	 * changes so tracked-deleted citations are skipped and damaged codes are flagged (the add-in skips the per-field
	 * lookups when a story has no revisions); a plain read (popup labels) leaves it out.
	 */
	async readFields(opts: { checkTracked?: boolean } = {}): Promise<DocField[]> {
		const infos = await this.host.call<FieldInfo[]>("doc.fields", opts.checkTracked ? { checkTracked: true } : {});
		return infos.map((f) => ({ ...f, parsed: parseFieldCode(f.code) }));
	}

	/** Write document preferences XML, skipping the Word COM call when the serialized XML is unchanged. */
	private async writePrefs(p: DocPrefs, prevXml?: string | null): Promise<boolean> {
		const xml = buildPrefsXml(p);
		if (prevXml != null && xml === prevXml) return false;
		await this.host.call("doc.setPrefs", { xml });
		return true;
	}

	// ---- resolving cited items -------------------------------------------------------------------------------

	/** Resolve cited items against the library (a merged duplicate is followed through dc:replaces); items gone from it keep their embedded copy. */
	async resolveAll(items: CitationItem[]): Promise<Map<CitationItem, Resolved>> {
		const keys = new Set<string>();
		for (const ci of items) for (const k of keysOfCitationItem(ci)) keys.add(k);
		const lib = await this.libraryItems([...keys]);
		// items whose key is gone from the library: a merged duplicate keeps the old URI in dc:replaces
		const lost: string[] = [];
		for (const ci of items) if (!keysOfCitationItem(ci).some((k) => lib.has(k))) lost.push(...(ci.uris ?? []));
		let replaced: Record<string, string> = {};
		if (lost.length) replaced = await this.host.call("lib.byUri", { uris: [...new Set(lost)] });
		const extra = await this.libraryItems([...new Set(Object.values(replaced))]);
		const out = new Map<CitationItem, Resolved>();
		for (const ci of items) {
			let hit: LibraryHit | undefined;
			let replacedFrom: string | undefined;
			for (const k of keysOfCitationItem(ci)) {
				if (lib.has(k)) {
					hit = lib.get(k);
					break;
				}
			}
			if (!hit) {
				for (const u of ci.uris ?? []) {
					const nk = replaced[u];
					if (nk && extra.has(nk)) {
						hit = extra.get(nk);
						replacedFrom = u;
						break;
					}
				}
			}
			if (hit) {
				out.set(ci, {
					cslId: hit.itemKey,
					csl: libraryItemToCsl(hit.data),
					key: hit.itemKey,
					inLibrary: true,
					trashed: hit.trashed,
					data: hit.data,
					groupId: hit.groupId,
					replacedFrom,
				});
			} else if (ci.itemData) {
				const id = hashId((ci.uris ?? [])[0] ?? JSON.stringify(ci.itemData.title ?? ci.id));
				out.set(ci, { cslId: id, csl: { ...ci.itemData, id }, key: null, inLibrary: false, trashed: false });
			}
		}
		return out;
	}

	// ---- cursor -> cited items -------------------------------------------------------------------------------

	/** What the sidebar shows when the cursor is inside a citation: the items with their abstracts. */
	async describeCitation(cursor: {
		inField: boolean;
		kind?: string;
		code?: string;
		ref?: { story: string; idx: number };
		text?: string;
	}): Promise<CitationView | null> {
		if (!cursor.inField || cursor.kind !== "item" || !cursor.code || !cursor.ref) return null;
		const parsed = parseFieldCode(cursor.code);
		if (!parsed || parsed.kind !== "item") return null;
		const data = parsed.data;
		const res = await this.resolveAll(data.citationItems);
		const items: CitedItemView[] = data.citationItems.map((ci) => viewOfCitationItem(ci, res.get(ci)));
		return { ref: cursor.ref, citationID: data.citationID, items, text: cursor.text ?? "" };
	}

	/** Instant first paint of the popup: the items as embedded in the field code, no host call and no formatting. */
	quickView(code: string): PopupCitation | null {
		const parsed = parseFieldCode(code);
		if (!parsed || parsed.kind !== "item") return null;
		const items: PopupItemView[] = parsed.data.citationItems.map((ci) => ({
			...viewOfCitationItem(ci, undefined),
			reference: [],
			missing: false,
			cslId: guessCslId(ci),
			pending: true,
		}));
		return { citationID: parsed.data.citationID, items };
	}

	/** Compile the document's citation style ahead of the first popup/refresh (call once after init()). */
	async warmUp(): Promise<void> {
		try {
			const prefs = (await this.docState()).prefs;
			const d = this.defaults;
			await this.formatter(prefs ? styleUrlToId(prefs.styleId) : d.style, prefs ? prefs.locale : d.locale);
		} catch {
			/* no document or style yet: the first real use reports it */
		}
	}

	/** What the citation popup shows: each cited item with its full reference in the document's style. */
	async describeForPopup(code: string): Promise<PopupCitation | null> {
		const parsed = parseFieldCode(code);
		if (!parsed || parsed.kind !== "item") return null;
		const data = parsed.data;
		const res = await this.resolveAll(data.citationItems);
		// every cited item's reference from one request: the items as uncited, so each gets its own bibliography entry
		const refs = new Map<string, Run[]>();
		try {
			const prefs = (await this.docState()).prefs;
			const d = this.defaults;
			const fmt = await this.formatter(prefs ? styleUrlToId(prefs.styleId) : d.style, prefs ? prefs.locale : d.locale);
			const cslById = new Map<string, CslItem>();
			for (const r of res.values()) cslById.set(r.cslId, r.csl);
			if (cslById.size) {
				const out = await fmt.format([], cslById, [...cslById.keys()], true);
				for (const e of out.bibliography?.all ?? []) if (e.ids.length === 1 && e.defaultRuns.length) refs.set(e.ids[0]!, e.defaultRuns);
			}
		} catch {
			// no style, or Zinc not running: a plain reference instead
		}
		const items: PopupItemView[] = data.citationItems.map((ci) => {
			const r = res.get(ci);
			const view = viewOfCitationItem(ci, r);
			let reference: Run[] = [];
			const entry = r ? refs.get(r.cslId) : undefined;
			if (entry?.length) reference = stripNumberLabel(entry);
			if (!reference.length && (r || ci.itemData)) reference = [{ t: plainReference(view) }];
			return { ...view, reference, missing: !r, cslId: r?.cslId ?? guessCslId(ci) };
		});
		return { citationID: data.citationID, items };
	}

	/** Tray entries for editing an existing citation. */
	async picksFromCitation(code: string): Promise<{ picks: Pick[]; citationID: string } | null> {
		const parsed = parseFieldCode(code);
		if (!parsed || parsed.kind !== "item") return null;
		const res = await this.resolveAll(parsed.data.citationItems);
		const picks: Pick[] = [];
		for (const ci of parsed.data.citationItems) {
			const r = res.get(ci);
			if (!r) continue;
			picks.push({
				key: r.key,
				cslId: r.cslId,
				csl: r.csl,
				// the citation keeps the URIs it was written with (they may name a group library or another account); only an item without any gets a new one
				uris: ci.uris?.length ? ci.uris : r.key ? [this.uriForItem(r.key, r.groupId)] : [],
				inLibrary: r.inLibrary,
				title: String(r.csl.title ?? ""),
				creators: authorsOf(r.csl, 3),
				year: issuedYear(r.csl),
				locator: ci.locator ?? "",
				label: ci.label ?? "page",
				prefix: ci.prefix ?? "",
				suffix: ci.suffix ?? "",
				suppressAuthor: !!ci["suppress-author"],
			});
		}
		return { picks, citationID: parsed.data.citationID };
	}

	// ---- building fields -------------------------------------------------------------------------------------

	private citationDataFromPicks(picks: Pick[], citationID: string, noteIndex = 0, keep: CitationData["properties"] = {}): CitationData {
		return {
			citationID,
			properties: { ...keep, formattedCitation: "", plainCitation: "", noteIndex },
			citationItems: picks.map((p) => {
				const nid = p.key ? numericId(p.key) : typeof p.csl.id === "number" ? p.csl.id : numericId(p.cslId);
				const ci: CitationItem = {
					id: nid,
					uris: p.uris,
					itemData: { ...p.csl, id: nid },
				};
				if (p.locator.trim()) {
					ci.locator = p.locator.trim();
					ci.label = p.label || "page";
				}
				if (p.prefix) ci.prefix = p.prefix;
				if (p.suffix) ci.suffix = p.suffix;
				if (p.suppressAuthor) ci["suppress-author"] = true;
				return ci;
			}),
			schema: CITATION_SCHEMA,
		};
	}

	/** Preferences for a document that has none: the default style, and the field type of this word processor (Word's
	 * "Field", LibreOffice's "ReferenceMark"; host.info names it), which Zotero checks before it touches the document. */
	private newPrefs(): DocPrefs {
		const d = this.defaults;
		const p = defaultPrefs(d.style, d.locale);
		if (this.info?.fieldType) p.fieldType = this.info.fieldType;
		return p;
	}

	/**
	 * A citation formatted on its own, as Zotero's writeDelayedCitation does when "Automatically update citations" is off:
	 * no other citation and no bibliography is touched, so numbering is only what a one-citation document would show.
	 */
	private async previewCitation(
		data: CitationData,
		fmt: AppFormatter,
	): Promise<{ runs: Run[]; plain: string; rtf: string; noteIndex: number }> {
		const res = await this.resolveAll(data.citationItems);
		const cslById = new Map<string, CslItem>();
		for (const r of res.values()) cslById.set(r.cslId, r.csl);
		const noteIndex = fmt.style.xclass === "note" ? 1 : 0;
		let runs: Run[];
		if (data.properties.custom) runs = richToRuns(data.properties.custom);
		else {
			const items = data.citationItems.flatMap((ci) => {
				const r = res.get(ci);
				return r ? [docCitationItem(ci, r)] : [];
			});
			const out = await fmt.format([{ citationID: "preview", noteIndex, items, unsorted: data.properties.unsorted }], cslById, [], false);
			runs = out.citations.get("preview")?.runs ?? [{ t: "(missing item)" }];
		}
		return { runs, plain: runsToPlain(runs), rtf: runsToRtf(runs), noteIndex };
	}

	/**
	 * Load one citation field for delayed edit/split without scanning the whole document when possible:
	 * uses caller-supplied code first, then O(1) doc.cursor if the cursor sits on `ref`, and falls back to readFields().
	 */
	private async readSingleCitation(
		ref: { story: string; idx: number },
		citationID: string,
		hint?: { code?: string; text?: string; needText?: boolean },
	): Promise<{ data: CitationData; text: string; fields?: DocField[] }> {
		const parseChecked = (code: string): CitationData => {
			const parsed = parseFieldCode(code);
			if (!parsed || parsed.kind !== "item" || parsed.data.citationID !== citationID)
				throw new Error("The document changed under the sidebar. Refresh and try again.");
			return parsed.data;
		};
		if (hint?.code && (!hint.needText || hint.text !== undefined)) {
			return { data: parseChecked(hint.code), text: hint.text ?? "" };
		}
		const c = await this.host.call<any>("doc.cursor").catch(() => null);
		if (c?.inField && c.kind === "item" && c.ref?.story === ref.story && c.ref?.idx === ref.idx && typeof c.code === "string") {
			return { data: parseChecked(c.code), text: String(c.text ?? "") };
		}
		const fields = await this.readFields({ checkTracked: true });
		const cur = fields.find((f) => f.story === ref.story && f.idx === ref.idx);
		if (!cur || cur.parsed?.kind !== "item" || cur.parsed.data.citationID !== citationID)
			throw new Error("The document changed under the sidebar. Refresh and try again.");
		return { data: cur.parsed.data, text: cur.text, fields };
	}

	/** What doc.insert and doc.delete compare the document with (`expect`), taken before the fields are read: a change during the read shows too. */
	private beforeRead(): Promise<object | undefined> {
		return this.host.call<object>("doc.signature").catch(() => undefined);
	}

	private async docFieldsSignature(): Promise<string | null> {
		const s = await this.host.call<{ fields?: string }>("doc.signature").catch(() => null);
		return typeof s?.fields === "string" ? s.fields : null;
	}

	/** Drop a cached delayed-dirty mark if Word's field counts changed externally (e.g. Ctrl+Z undid the first delayed edit and its bibliography notice). */
	private async checkDelayedDirtyBeforeEdit(st: DocState): Promise<void> {
		const key = this.docKey(st);
		const prev = this.delayedDirtyDocs.get(key);
		if (prev == null) return;
		const cur = await this.docFieldsSignature();
		if (cur !== null && cur !== prev) this.delayedDirtyDocs.delete(key);
	}

	/**
	 * Record that a delayed edit made the document out of date. On the first delayed edit after the document was up to
	 * date, replace any bibliography field's text with Zotero's out-of-date notice so the user is not misled; subsequent
	 * delayed edits skip scanning and touch nothing else. Returns how many bibliography fields were updated.
	 */
	private async markDelayedEdit(
		st: DocState,
		prefs: DocPrefs,
		opts: { knownFields?: DocField[]; fieldsChanged?: boolean } = {},
	): Promise<number> {
		const key = this.docKey(st);
		if (this.delayedDirtyDocs.has(key)) {
			if (opts.fieldsChanged && this.delayedDirtyDocs.get(key) !== null) {
				this.delayedDirtyDocs.set(key, await this.docFieldsSignature());
			}
			return 0;
		}
		if (!prefs.hasBibliography && !opts.knownFields) {
			this.delayedDirtyDocs.set(key, null);
			return 0;
		}
		const fields = opts.knownFields ?? (await this.readFields({ checkTracked: true }));
		const bibls = fields.filter((f) => f.kind === "bibl");
		const writes: Record<string, unknown>[] = [];
		for (const b of bibls) {
			if (normFieldText(b.text) === normFieldText(DELAYED_BIBLIOGRAPHY_NOTICE)) continue;
			// the notice is not an edit of the list: the code stops saying what the list read like
			const data = b.parsed?.kind === "bibl" && LIST_TEXT_KEY in b.parsed.data ? { ...b.parsed.data } : null;
			if (data) delete data[LIST_TEXT_KEY];
			writes.push({
				ref: { story: b.story, idx: b.idx, kind: "bibl" },
				...(data ? { code: buildBiblCode(data) } : {}),
				runs: [{ t: DELAYED_BIBLIOGRAPHY_NOTICE }],
			});
		}
		if (writes.length === 1) await this.host.call("doc.set", writes[0]!);
		else if (writes.length > 1) await this.host.call("doc.setMany", { items: writes });
		this.delayedDirtyDocs.set(key, bibls.length > 0 ? await this.docFieldsSignature() : null);
		return writes.length;
	}

	/** Insert a citation at the cursor, then format the whole document (or only the new citation when automatic updates are off). */
	async insertCitation(picks: Pick[], opts: InsertOptions = {}): Promise<RefreshReport> {
		if (picks.length === 0) throw new Error("Pick at least one item.");
		const st = await this.docState();
		const prefs = st.prefs ? structuredClone(st.prefs) : this.newPrefs();
		let prefsDirty = !st.prefs;
		const f = await this.formatter(styleUrlToId(prefs.styleId), prefs.locale);
		const note = f.style.xclass === "note";
		if (note && prefs.noteType === 0) {
			prefs.noteType = 1;
			prefsDirty = true;
		}
		const placement = note ? (prefs.noteType === 2 ? "endnote" : "footnote") : "inline";
		const citationID = opts.citationID ?? newCitationID();
		const data = this.citationDataFromPicks(picks, citationID);
		if (prefs.delayCitationUpdates) {
			// formatted before the edit, so Word keeps painting while Zinc works
			const p = await this.previewCitation(data, f);
			data.properties = { ...data.properties, formattedCitation: wrapDelayedRtf(p.rtf), plainCitation: p.plain, noteIndex: p.noteIndex };
			return this.edit("Insert citation", async () => {
				await this.checkDelayedDirtyBeforeEdit(st);
				const where = await atPosition(opts.at);
				await this.host.call("doc.insert", { kind: "item", code: buildItemCode(data), runs: markRunsDelayed(p.runs), placement, ...where });
				if (prefsDirty) await this.writePrefs(prefs, st.prefsXml);
				const bibNotice = await this.markDelayedEdit(st, prefs, { fieldsChanged: true });
				return {
					citations: 1,
					updated: 1 + bibNotice,
					bibliographies: bibNotice,
					missing: [],
					style: styleUrlToId(prefs.styleId),
					changed: ["item#new:preview", ...(bibNotice ? ["bibl:notice"] : [])],
				};
			});
		}
		// an existing document, the items in the library: Zinc can do the whole insert itself (body, footnotes, endnotes, and note styles)
		if (st.prefs && !opts.at && !opts.citationID) {
			const done = await this.insertThroughZinc(picks, st, f);
			if (done) return done;
		}
		const startedAt = this.now();
		const expect = await this.beforeRead();
		const fields = await this.readFields({ checkTracked: true });
		// the app may have been closed or restarted since it last saw this document: found out now, not inside the edit
		await f.ensureSession(this.sessionId(st));
		// where the new citation comes among the others is known only once Word has it, so it is not in the plan
		return this.editAfterFormatting("Insert citation", { fields, state: st, prefs }, async (ahead) => {
			const where = await atPosition(opts.at);
			const code = buildItemCode(data);
			const put = await this.host.call<InsertedAt>("doc.insert", { kind: "item", code, text: "…", placement, expect, ...where });
			return this.refreshAllInternal({
				mode: "edit",
				ahead,
				fields: withInserted(fields, put, "item", code, "…"), // undefined: read them again
				state: st,
				prefs,
				prefsDirty,
				touchedIds: new Set([citationID]),
				startedAt,
			});
		});
	}

	/** Set once a host said it has no doc.addCitation (Office.js, LibreOffice, the demo): not asked again. */
	private noZincInsert = false;
	private preparedAt = -Infinity;

	/** The user turned to the search box: the add-in does now what Word only does slowly the first time (doc.prepare). */
	prepareInsert(): void {
		if (this.noZincInsert || this.now() - this.preparedAt < 30_000) return;
		this.preparedAt = this.now();
		void this.host.call("doc.prepare").catch(() => { });
	}

	/** Stop an unfinished early-start prepare (e.g. when focus returns to the Word document). */
	cancelPrepare(): void {
		if (this.noZincInsert) return;
		void this.host.call("doc.cancelPrepare").catch(() => { });
	}

	/**
	 * The insert as Zinc does it for every word processor it serves (doc.addCitation: the add-in only carries out Zinc's
	 * commands). Null when the add-in or Zinc cannot, with the document untouched: the sidebar then inserts itself.
	 */
	private async insertThroughZinc(picks: Pick[], st: DocState, f: AppFormatter): Promise<RefreshReport | null> {
		// only library items: an embedded copy or a group library's item keeps its own address, which Zinc would replace
		if (this.noZincInsert || picks.some((p) => !p.key || !p.inLibrary || p.uris.some((u) => u.includes("/groups/")))) return null;
		const items = picks.map((p) => ({
			key: p.key,
			locator: p.locator,
			label: p.label,
			prefix: p.prefix,
			suffix: p.suffix,
			suppressAuthor: p.suppressAuthor,
		}));
		let r: { ok: boolean; citations?: number; bibliographies?: number; updated?: number };
		try {
			r = await this.host.call("doc.addCitation", { name: this.undoName ?? "Insert citation", citation: { items } });
		} catch (e) {
			// any other failure may have left the citation in the document: inserting again would add it twice
			if (!/unknown method/i.test(String(e))) throw e;
			this.noZincInsert = true;
			return null;
		}
		if (!r.ok) return null;
		// Zinc wrote past this sidebar's formatting session: its next request sends the whole document again
		await f.close(this.sessionId(st)).catch(() => { });
		this.labelCache = null;
		this.delayedDirtyDocs.delete(this.docKey(st));
		return {
			citations: r.citations ?? 0,
			updated: r.updated ?? 0,
			bibliographies: r.bibliographies ?? (st.prefs?.hasBibliography ? 1 : 0),
			missing: [],
			style: styleUrlToId(st.prefs!.styleId),
			changed: ["item#new:zinc"],
		};
	}

	/**
	 * Replace the items/locators of an existing citation, then format the whole document (or only this citation when
	 * automatic updates are off). Like Zotero's prepareForEditing the custom text and the item order are kept while the
	 * cached text and the keep-my-edits flag are dropped.
	 */
	async updateCitation(
		ref: { story: string; idx: number },
		citationID: string,
		picks: Pick[],
		opts: { code?: string } = {},
	): Promise<RefreshReport> {
		if (picks.length === 0) throw new Error("A citation needs at least one item (use Delete to remove it).");
		const st = await this.docState();
		const prefs = st.prefs ? structuredClone(st.prefs) : this.newPrefs();
		const prefsDirty = !st.prefs;
		if (prefs.delayCitationUpdates) {
			const { data: origData, fields: fallbackFields } = await this.readSingleCitation(ref, citationID, { code: opts.code });
			const old = origData.properties;
			const data = this.citationDataFromPicks(picks, citationID, old.noteIndex ?? 0, prepareForEditing(old));
			const f = await this.formatter(styleUrlToId(prefs.styleId), prefs.locale);
			const p = await this.previewCitation(data, f);
			data.properties = { ...data.properties, formattedCitation: wrapDelayedRtf(p.rtf), plainCitation: p.plain };
			return this.edit("Edit citation", async () => {
				if (prefsDirty) await this.writePrefs(prefs, st.prefsXml);
				await this.checkDelayedDirtyBeforeEdit(st);
				await this.host.call("doc.set", {
					ref: { ...ref, kind: "item", cid: citationID },
					code: buildItemCode(data),
					runs: markRunsDelayed(p.runs),
				});
				const bibNotice = await this.markDelayedEdit(st, prefs, { knownFields: fallbackFields });
				return {
					citations: 1,
					updated: 1 + bibNotice,
					bibliographies: bibNotice,
					missing: [],
					style: styleUrlToId(prefs.styleId),
					changed: ["item#" + ref.idx + ":preview", ...(bibNotice ? ["bibl:notice"] : [])],
				};
			});
		}
		const startedAt = this.now();
		const fields = await this.readFields({ checkTracked: true });
		const curIdx = fields.findIndex((f) => f.story === ref.story && f.idx === ref.idx);
		const cur = curIdx >= 0 ? fields[curIdx] : undefined;
		if (!cur || cur.parsed?.kind !== "item" || cur.parsed.data.citationID !== citationID)
			throw new Error("The document changed under the sidebar. Refresh and try again.");
		const origData = cur.parsed.data;
		const old = origData.properties;
		const data = this.citationDataFromPicks(picks, citationID, old.noteIndex ?? 0, prepareForEditing(old));
		// patch the edited citation in memory so refreshAllInternal formats and writes it in one doc.setMany without a second scan or double write
		const patched: DocField = { ...cur, parsed: { kind: "item", data } };
		const nextFields = fields.slice();
		nextFields[curIdx] = patched;
		return this.editAfterFormatting("Edit citation", { fields: nextFields, state: st, prefs }, (ahead) =>
			this.refreshAllInternal({
				mode: "edit",
				ahead,
				fields: nextFields,
				state: st,
				prefs,
				prefsDirty,
				origItemData: new Map([[patched, origData]]),
				startedAt,
			}),
		);
	}

	/** A multi-item citation becomes one citation per item, one after another (locator, prefix and suffix stay with their item). */
	async splitCitation(
		ref: { story: string; idx: number },
		citationID: string,
		opts: { allowProtected?: boolean; code?: string; text?: string } = {},
	): Promise<RefreshReport> {
		const st = await this.docState();
		const prefs = st.prefs ? structuredClone(st.prefs) : this.newPrefs();
		const prefsDirty = !st.prefs;
		let curData: CitationData;
		let visibleText: string;
		let startedAt: number | undefined;
		let scan: { fields: DocField[]; at: number; expect?: object } | undefined;
		if (prefs.delayCitationUpdates) {
			const hit = await this.readSingleCitation(ref, citationID, { code: opts.code, text: opts.text, needText: !opts.allowProtected });
			curData = hit.data;
			visibleText = hit.text;
		} else {
			startedAt = this.now();
			const expect = await this.beforeRead();
			const fields = await this.readFields({ checkTracked: true });
			const at = fields.findIndex((f) => f.story === ref.story && f.idx === ref.idx);
			const cur = fields[at];
			if (!cur || cur.parsed?.kind !== "item" || cur.parsed.data.citationID !== citationID)
				throw new Error("The document changed under the sidebar. Refresh and try again.");
			scan = { fields, at, expect };
			curData = cur.parsed.data;
			visibleText = cur.text;
		}
		if (curData.citationItems.length < 2) throw new Error("This citation has only one item.");
		const pr = curData.properties;
		if (!opts.allowProtected && (pr.custom || pr.dontUpdate || isHandEdited(pr, visibleText))) {
			throw new Error("This citation has custom or hand-edited text that a split would replace. Confirm the split first.");
		}
		const parts = splitCitationData(curData);
		let delayedRuns: Run[][] | null = null;
		if (prefs.delayCitationUpdates) {
			const f = await this.formatter(styleUrlToId(prefs.styleId), prefs.locale);
			delayedRuns = [];
			for (const part of parts) {
				const p = await this.previewCitation(part, f);
				part.properties = {
					...part.properties,
					formattedCitation: wrapDelayedRtf(p.rtf),
					plainCitation: p.plain,
					noteIndex: part.properties.noteIndex ?? p.noteIndex,
				};
				delayedRuns.push(markRunsDelayed(p.runs));
			}
		}
		const write = async (ahead?: Ahead): Promise<RefreshReport> => {
			// the new fields are inserted first and the original is rewritten last, so until the very end the original is intact
			let inserted = 0;
			let first: InsertedAt | undefined;
			try {
				if (prefs.delayCitationUpdates) await this.checkDelayedDirtyBeforeEdit(st);
				// each new field goes straight after the original, last item first, so they end up in the original order
				for (let i = parts.length - 1; i >= 1; i--) {
					const put = await this.host.call<InsertedAt>("doc.insert", {
						kind: "item",
						code: buildItemCode(parts[i]!),
						...(delayedRuns ? { runs: delayedRuns[i]! } : { text: "…" }),
						after: { story: ref.story, idx: ref.idx },
						...(first ? {} : { expect: scan?.expect }), // the first insert is itself a change: the others cannot match
					});
					first ??= put;
					inserted++;
				}
				await this.host.call("doc.set", {
					ref: { ...ref, kind: "item", cid: citationID },
					code: buildItemCode(parts[0]!),
					...(delayedRuns ? { runs: delayedRuns[0]! } : {}),
				});
			} catch (e) {
				const why = e instanceof Error ? e.message : String(e);
				try {
					await this.removeInsertedParts(ref, parts.slice(parts.length - inserted));
				} catch {
					throw new Error(
						`The split failed (${why}) and could not be fully undone. Press Ctrl+Z in Word to restore the citation.`,
					);
				}
				throw new Error(`The split failed (${why}). The original citation is unchanged.`);
			}
			if (prefs.delayCitationUpdates) {
				if (prefsDirty) await this.writePrefs(prefs, st.prefsXml);
				const bibNotice = await this.markDelayedEdit(st, prefs, { fieldsChanged: true });
				return {
					citations: parts.length,
					updated: parts.length + bibNotice,
					bibliographies: bibNotice,
					missing: [],
					style: styleUrlToId(prefs.styleId),
					changed: [...parts.map((_, i) => `item#split${i}:preview`), ...(bibNotice ? ["bibl:notice"] : [])],
				};
			}
			return this.refreshAllInternal({
				mode: "edit",
				ahead,
				fields: scan && first && withSplit(scan.fields, scan.at, first, parts, "…"), // undefined: read them again
				state: st,
				prefs,
				prefsDirty,
				touchedIds: new Set(parts.map((p) => p.citationID)),
				startedAt,
			});
		};
		if (!scan) return this.edit("Split citation", write);
		const { fields, at } = scan;
		const split = parts.map((data): DocField => ({ ...fields[at]!, parsed: { kind: "item", data } }));
		const planned = [...fields.slice(0, at), ...split, ...fields.slice(at + 1)];
		return this.editAfterFormatting("Split citation", { fields: planned, state: st, prefs }, write);
	}

	/** Rollback of a failed split: delete the fields just inserted after `ref` (matched by their citation IDs, highest index first). */
	private async removeInsertedParts(ref: { story: string; idx: number }, made: CitationData[]): Promise<void> {
		if (!made.length) return;
		const ids = new Set(made.map((m) => m.citationID));
		const doomed = (await this.readFields({ checkTracked: true })).filter(
			(f) => f.story === ref.story && f.parsed?.kind === "item" && ids.has(f.parsed.data.citationID),
		);
		doomed.sort((a, b) => b.idx - a.idx);
		for (const f of doomed)
			await this.host.call("doc.delete", {
				ref: { story: f.story, idx: f.idx, kind: "item", cid: f.parsed?.kind === "item" ? f.parsed.data.citationID : undefined },
			});
	}

	/** Write the merges, inside an edit. Returns how many fields were removed. */
	private async writeMerges(runs: MergeRun[]): Promise<number> {
		const doomed: ItemField[] = [];
		const rewritten: ItemField[] = [];
		try {
			for (const { first, rest, data } of runs) {
				await this.host.call("doc.set", {
					ref: { story: first.story, idx: first.idx, kind: "item", cid: first.parsed.data.citationID },
					code: buildItemCode(data),
				});
				rewritten.push(first);
				doomed.push(...rest);
			}
			// deletions last, highest index first, so no pending index moves
			doomed.sort((a, b) => b.idx - a.idx);
			for (const f of doomed)
				await this.host.call("doc.delete", { ref: { story: f.story, idx: f.idx, kind: "item", cid: f.parsed.data.citationID } });
		} catch (e) {
			// put the first citation of each run back as it was: nothing is lost, the touching citations simply stay separate
			for (const first of rewritten)
				await this.host
					.call("doc.set", {
						ref: { story: first.story, idx: first.idx, kind: "item", cid: first.parsed.data.citationID },
						code: first.code,
					})
					.catch(() => { });
			throw new Error(
				`Merging adjacent citations failed (${e instanceof Error ? e.message : String(e)}); the citations were left as they were. Ctrl+Z in Word undoes anything partial.`,
			);
		}
		return doomed.length;
	}

	/** Unlink every Zotero field (citations and bibliographies): the visible text stays, the codes go. Preferences are kept. */
	async unlinkCitations(): Promise<{ unlinked: number }> {
		const fields = await this.readFields({ checkTracked: true });
		if (!fields.length) return { unlinked: 0 };
		await this.beginEdit({ name: "Unlink citations" });
		try {
			// last field first: removing one only renumbers the fields after it in its story
			for (const f of [...fields].reverse()) {
				const kind = f.parsed?.kind ?? f.kind;
				const cid = f.parsed?.kind === "item" ? f.parsed.data.citationID : undefined;
				await this.host.call("doc.unlink", { ref: { story: f.story, idx: f.idx, kind, ...(cid ? { cid } : {}) } });
			}
		} finally {
			await this.host.call("doc.end");
		}
		return { unlinked: fields.length };
	}

	/**
	 * Move every citation of `fields` to where the document's note setting wants it (inline, footnote or endnote). Citations
	 * marked dontUpdate and bibliographies are left alone, and so is a citation in a note that has other text: it is part of
	 * what the user wrote there (the add-in answers `kept`). The caller refreshes afterwards.
	 */
	private async convertCitations(
		target: "inline" | "footnote" | "endnote",
		fields: DocField[],
	): Promise<{ converted: number; kept: number }> {
		const want = target === "inline" ? "main" : target === "footnote" ? "fn" : "en";
		const todo = fields.filter(
			(f) => f.parsed?.kind === "item" && f.story !== want && !f.parsed.data.properties.dontUpdate,
		);
		if (!todo.length) return { converted: 0, kept: 0 };
		let kept = 0;
		await this.edit("Convert citations", async () => {
			// last first: converting a citation only renumbers fields after it, never the ones still waiting
			let done = 0;
			for (const f of [...todo].reverse()) {
				const cid = f.parsed?.kind === "item" ? f.parsed.data.citationID : undefined;
				try {
					// the add-in creates the replacement first and removes the original only then, so a failure leaves this citation as it was
					const r = await this.host.call<{ kept?: boolean }>("doc.convert", {
						ref: { story: f.story, idx: f.idx, kind: "item", cid },
						target,
						code: f.code,
					});
					if (r?.kept) kept++;
				} catch (e) {
					throw new Error(
						`Moving citations failed after ${done} of ${todo.length} (${e instanceof Error ? e.message : String(e)}). The failing citation was not changed; Ctrl+Z in Word undoes the ones already moved.`,
					);
				}
				done++;
			}
		});
		return { converted: todo.length - kept, kept };
	}

	async deleteCitation(ref: { story: string; idx: number }, citationID: string): Promise<RefreshReport> {
		const st = await this.docState();
		const prefs = st.prefs ? structuredClone(st.prefs) : this.newPrefs();
		if (prefs.delayCitationUpdates) {
			return this.edit("Delete citation", async () => {
				await this.checkDelayedDirtyBeforeEdit(st);
				await this.host.call("doc.delete", { ref: { ...ref, kind: "item", cid: citationID } });
				const bibNotice = await this.markDelayedEdit(st, prefs, { fieldsChanged: true });
				return {
					citations: 0,
					updated: bibNotice,
					bibliographies: bibNotice,
					missing: [],
					style: styleUrlToId(prefs.styleId),
					changed: ["item#" + ref.idx + ":delete", ...(bibNotice ? ["bibl:notice"] : [])],
				};
			});
		}
		const startedAt = this.now();
		const expect = await this.beforeRead();
		const planned = (await this.readFields({ checkTracked: true })).filter((f) => f.story !== ref.story || f.idx !== ref.idx);
		return this.editAfterFormatting("Delete citation", { fields: planned, state: st, prefs }, async (ahead) => {
			const gone = await this.host.call<{ removed?: number }>("doc.delete", { ref: { ...ref, kind: "item", cid: citationID }, expect });
			// one field less: the later ones of its story moved up. Anything else (or a host that does not say): read them again
			const fields =
				gone.removed === 1 ? planned.map((f) => (f.story === ref.story && f.idx > ref.idx ? { ...f, idx: f.idx - 1 } : f)) : undefined;
			return this.refreshAllInternal({ mode: "edit", ahead, fields, state: st, prefs, startedAt });
		});
	}

	/** Insert the bibliography at the cursor (or refresh it when the document already has one). */
	async insertBibliography(opts: { at?: InsertOptions["at"] } = {}): Promise<RefreshReport> {
		const startedAt = this.now();
		const expect = await this.beforeRead();
		const fields = await this.readFields({ checkTracked: true });
		const st = await this.docState();
		const prefs = st.prefs ? structuredClone(st.prefs) : this.newPrefs();
		const prefsDirty = !st.prefs;
		const mode = prefs.delayCitationUpdates ? "refresh" : "edit";
		if (!fields.some((f) => f.kind === "bibl")) {
			const code = buildBiblCode();
			// where the bibliography goes changes nothing about how the document is formatted, so this plan is exact
			const bibl: DocField = { story: "main", idx: 0, kind: "bibl", code, text: "", start: 0, end: 0, parsed: parseFieldCode(code) };
			return this.editAfterFormatting("Insert bibliography", { fields: [...fields, bibl], state: st, prefs }, async (ahead) => {
				const where = await atPosition(opts.at);
				const put = await this.host.call<InsertedAt>("doc.insert", { kind: "bibl", code, text: "…", expect, ...where });
				prefs.hasBibliography = true;
				return this.refreshAllInternal({
					mode,
					ahead,
					fields: withInserted(fields, put, "bibl", code, "…"), // undefined: read them again
					state: st,
					prefs,
					prefsDirty: true,
					forceBib: true,
					startedAt,
				});
			});
		}
		return this.refreshAllInternal({ mode, fields, state: st, prefs, prefsDirty, startedAt });
	}

	/** Change the document's citation style and/or locale and reformat everything. */
	async setStyle(styleId: string, locale: string): Promise<RefreshReport> {
		const st = await this.docState(); // read from the document each time, so a failed change is not remembered here
		const prefs = st.prefs ? structuredClone(st.prefs) : this.newPrefs();
		const wasNote = prefs.noteType !== 0;
		prefs.styleId = styleIdToUrl(styleId);
		prefs.locale = locale;
		// as Zotero's document preferences: a new style gets its Bibliography style format on the next bibliography write
		prefs.bibliographyStyleHasBeenSet = false;
		const f = await this.formatter(styleId, locale);
		const isNote = f.style.xclass === "note";
		prefs.noteType = isNote ? prefs.noteType || 1 : 0;
		const startedAt = this.now();
		const fields = await this.readFields({ checkTracked: true });
		return this.editAfterFormatting("Change citation style", { fields, state: st, prefs }, async (ahead) => {
			// switching between an in-text and a note style moves the existing citations into / out of the notes. Only then: within
			// a class a citation stays where the user put it (an in-text citation inside their own footnote). The preferences are
			// written after the move, in the same edit: a move that fails leaves the old class in the document, so asking again
			// sees the change of class again and moves what is left.
			const conv =
				wasNote !== isNote
					? await this.convertCitations(!isNote ? "inline" : prefs.noteType === 2 ? "endnote" : "footnote", fields)
					: { converted: 0, kept: 0 };
			const report = await this.refreshAllInternal({
				mode: "style",
				ahead,
				fields: conv.converted ? undefined : fields,
				state: st,
				prefs,
				prefsDirty: true,
				forceBib: true,
				startedAt,
			});
			if (conv.kept) report.stayedInNotes = conv.kept;
			return report;
		});
	}

	/** Footnotes or endnotes for a note style: existing citations are converted, then everything is reformatted. In-text styles ignore it. */
	async setNoteType(noteType: 1 | 2): Promise<RefreshReport | null> {
		const st = await this.docState();
		const prefs = st.prefs ? structuredClone(st.prefs) : this.newPrefs();
		const f = await this.formatter(styleUrlToId(prefs.styleId), prefs.locale);
		if (f.style.xclass !== "note") return null;
		prefs.noteType = noteType;
		const startedAt = this.now();
		const fields = await this.readFields({ checkTracked: true });
		return this.editAfterFormatting("Change note type", { fields, state: st, prefs }, async (ahead) => {
			const conv = await this.convertCitations(noteType === 2 ? "endnote" : "footnote", fields);
			const report = await this.refreshAllInternal({
				mode: "style",
				ahead,
				fields: conv.converted ? undefined : fields,
				state: st,
				prefs,
				prefsDirty: true,
				startedAt,
			});
			if (conv.kept) report.stayedInNotes = conv.kept;
			return report;
		});
	}

	/** "Automatically update citations": off means a new or edited citation is formatted on its own and only Refresh updates the rest. */
	async setAutoUpdate(auto: boolean): Promise<void> {
		const st = await this.docState();
		const prefs = st.prefs ? structuredClone(st.prefs) : this.newPrefs();
		if (st.prefs && prefs.delayCitationUpdates === !auto) return;
		prefs.delayCitationUpdates = !auto;
		await this.writePrefs(prefs, st.prefsXml);
	}

	/**
	 * Apply the user's answer to the slow-update prompt (>15 s):
	 * - "yes": turn off automatic updates for this document and don't ask again;
	 * - "no": keep automatic updates on and don't ask again in this session;
	 * - "dontAsk": keep automatic updates on and record dontAskDelayCitationUpdates in the document preferences.
	 */
	async respondDelayPrompt(choice: "yes" | "no" | "dontAsk"): Promise<void> {
		const st = await this.docState();
		this.delayPromptedDocs.add(this.docKey(st));
		if (choice === "no") return;
		const prefs = st.prefs ? structuredClone(st.prefs) : this.newPrefs();
		if (choice === "yes") prefs.delayCitationUpdates = true;
		prefs.dontAskDelayCitationUpdates = true;
		await this.writePrefs(prefs, st.prefsXml);
	}

	/**
	 * The whole-document formatting pass shared by refreshAll (which then writes the result back) and docLabels (which
	 * only reads it): read the fields, resolve the cited items, build the citation list in document order and format it.
	 * `probes` appends one synthetic one-item citation per distinct cited item after the real ones (see docLabels).
	 */
	private async formatDocument(
		opts: { probes?: boolean; wantBib?: boolean; fields?: DocField[]; state?: DocState; prefs?: DocPrefs; sessionSuffix?: string } = {},
	): Promise<DocFormat> {
		const fields = opts.fields ?? (await this.readFields({ checkTracked: true }));
		const items = fields.filter((f): f is DocField & { parsed: { kind: "item"; data: CitationData } } => f.parsed?.kind === "item");
		const bibls = fields.filter((f): f is DocField & { parsed: { kind: "bibl"; data: BibliographyData } } => f.parsed?.kind === "bibl");
		const st = opts.state ?? (await this.docState());
		let prefs = opts.prefs ?? (st.prefs ? structuredClone(st.prefs) : null);
		const missing: string[] = [];
		if (!prefs) prefs = this.newPrefs();
		const styleId = styleUrlToId(prefs.styleId);
		const base = {
			fields,
			items,
			bibls,
			st,
			prefs,
			styleId,
			missing,
			resolved: new Map<CitationItem, Resolved>(),
			docCitations: [] as DocCitation[],
			engineIds: [] as string[],
			probeIds: new Map<string, string>(),
			cslUris: new Map<string, string[]>(),
			uncitedIds: new Set<string>(),
		};
		if (items.length === 0 && bibls.length === 0) return { ...base, docId: null, fmt: null, out: null };
		const fmt = await this.formatter(styleId, prefs.locale);

		// uncited items listed in the bibliography field(s)
		const uncitedItems: CitationItem[] = [];
		for (const b of bibls)
			for (const u of b.parsed.data.uncited ?? []) {
				const uris = (Array.isArray(u) ? u : [u]).filter((x): x is string => typeof x === "string");
				if (uris.length) uncitedItems.push({ id: uris[0]!, uris });
			}
		const all = items.flatMap((f) => f.parsed.data.citationItems);
		const resolved = await this.resolveAll([...all, ...uncitedItems]);
		const cslById = new Map<string, CslItem>();
		for (const r of resolved.values()) cslById.set(r.cslId, r.csl);

		// citations in document order; the engine id is made unique so copy-pasted fields (same citationID) stay independent.
		// It is the citationID itself for its first field, so an inserted or deleted citation leaves the others' ids alone
		// (the app then reformats only what changed).
		const docCitations: DocCitation[] = [];
		const engineIds: string[] = [];
		const seenIds = new Map<string, number>();
		let ordinal = 0;
		for (const f of items) {
			ordinal++;
			const cid = String(f.parsed.data.citationID);
			const copies = seenIds.get(cid) ?? 0;
			seenIds.set(cid, copies + 1);
			const eid = copies === 0 ? cid : `${cid}~${copies}`;
			engineIds.push(eid);
			docCitations.push({
				citationID: eid,
				noteIndex: fmt.style.xclass === "note" ? f.note || ordinal : 0,
				items: f.parsed.data.citationItems.flatMap((ci) => {
					const r = resolved.get(ci);
					if (!r) {
						missing.push(String(ci.itemData?.title ?? ci.uris?.[0] ?? ci.id));
						return [];
					}
					return [docCitationItem(ci, r)];
				}),
				unsorted: f.parsed.data.properties.unsorted ? true : undefined,
			});
		}
		const probeIds = new Map<string, string>(); // CSL id -> engine id of its probe citation
		if (opts.probes) {
			const distinct = [...new Set(docCitations.flatMap((c) => c.items.map((i) => i.id)))];
			// a probe straight after a real citation of the same single item would render "Ibid."; start with another item
			const last = docCitations[docCitations.length - 1];
			if (distinct.length > 1 && last && last.items.length === 1 && last.items[0]!.id === distinct[0])
				distinct.push(distinct.shift()!);
			let note = docCitations.reduce((m, c) => Math.max(m, c.noteIndex), 0);
			distinct.forEach((id, i) => {
				const pid = `~probe~${i}`;
				probeIds.set(id, pid);
				docCitations.push({ citationID: pid, noteIndex: fmt.style.xclass === "note" ? ++note : 0, items: [{ id }] });
			});
		}
		const uncitedIds = uncitedItems.map((u) => resolved.get(u)?.cslId).filter((x): x is string => !!x);
		// bibliography editor state of the field code(s): item URIs -> CSL ids of the items resolved above
		const cslUris = new Map<string, string[]>();
		const idOfUri = new Map<string, string>();
		for (const [ci, r] of resolved) {
			const list = cslUris.get(r.cslId) ?? [];
			for (const u of ci.uris ?? []) {
				if (!list.includes(u)) list.push(u);
				idOfUri.set(u, r.cslId);
			}
			cslUris.set(r.cslId, list);
		}
		const idForUris = (v: unknown): string | undefined => {
			const uris = (Array.isArray(v) ? v : [v]).filter((x): x is string => typeof x === "string");
			for (const u of uris) if (idOfUri.has(u)) return idOfUri.get(u);
			for (const u of uris) {
				const k = uriToKey(u);
				if (k && cslById.has(k)) return k;
			}
			return undefined;
		};
		const omitted = new Set<string>();
		const custom = new Map<string, Run[]>();
		for (const b of bibls) {
			for (const o of b.parsed.data.omitted ?? []) {
				const id = idForUris(o);
				if (id) omitted.add(id);
			}
			for (const c of b.parsed.data.custom ?? []) {
				// [[uris], text] as Zotero stores it (the old id -> text hash form is not read)
				if (!Array.isArray(c) || typeof c[1] !== "string") continue;
				const id = idForUris(c[0]);
				const runs = id ? richToRuns(c[1]) : [];
				if (id && runs.length) custom.set(id, runs);
			}
		}
		// the app keeps the document's engine between refreshes, so the next one sends only what changed. Read-only passes
		// (popup labels, bibliography editor) use a suffix of their own so they do not advance the live document's session.
		const suffix = opts.sessionSuffix ?? (opts.probes ? "#labels" : "");
		const docId = this.sessionId(st) + suffix;
		const out = await fmt.formatDocument(docId, docCitations, cslById, uncitedIds, opts.wantBib ?? bibls.length > 0, {
			omitted,
			custom,
		});
		return { ...base, docId, resolved, docCitations, engineIds, probeIds, fmt, out, cslUris, uncitedIds: new Set(uncitedIds) };
	}

	/** Start one undoable edit of the document (doc.begin); the cached popup labels no longer hold once it changes. */
	private async beginEdit(p: { name: string }): Promise<void> {
		this.labelCache = null;
		await this.host.call("doc.begin", { name: this.undoName ?? p.name });
	}

	/** `write` as one undoable edit of the document. */
	private async edit<T>(name: string, write: () => Promise<T>): Promise<T> {
		await this.beginEdit({ name });
		try {
			return await write();
		} finally {
			await this.host.call("doc.end");
		}
	}

	/**
	 * One undoable edit that ends in a reformat. The app formats the document as the edit will leave it (`plan`: the fields
	 * as read, changed in memory) before doc.begin, so Word keeps painting while the app starts or works through a long
	 * document; inside the edit, the refresh then asks it only for what the plan could not know. `write` gets what that
	 * first pass reported and hands it to the refresh (`ahead`), which would otherwise miss those changes.
	 */
	private async editAfterFormatting<T>(
		name: string,
		plan: { fields: DocField[]; state: DocState; prefs: DocPrefs },
		write: (ahead: Ahead | undefined) => Promise<T>,
	): Promise<T> {
		const d = await this.formatDocument(plan);
		try {
			return await this.edit(name, () =>
				write(d.out ? { changedIds: d.out.changedIds ?? null, bibChanged: d.out.bibChanged } : undefined),
			);
		} catch (e) {
			// the app's session is ahead of the document: the next format starts from the whole of it
			if (d.fmt && d.docId) await d.fmt.close(d.docId).catch(() => { });
			throw e;
		}
	}

	private labelCache: {
		key: string; // from the fields as read: count, total code length, style
		sig: string | null; // doc.signature at that read: document, field counts per story, the add-in's writes, style
		at: number; // when the labels were computed
		labels: Promise<Map<string, string>>;
	} | null = null;

	/**
	 * Per cited item (by CSL id) the label the document shows for it: numeric styles -> its citation number ("[3]", "3."),
	 * author-date styles -> its in-text citation without the outer parentheses ("Smith et al., 2020"), note styles -> the
	 * short (subsequent-citation) form. It is the output of a one-item citation for that item appended after the real
	 * citations of a whole-document format pass, so numbering, et-al. and year-suffix disambiguation match the document.
	 * Every popup click asks for these, and reading the fields is the costly part (Word's UI thread, a few calls per field:
	 * seconds in a thesis with a thousand fields), so a cheap doc.signature comes first: same document, same field count
	 * per story and no write by the add-in since the last read -> the cached labels, with no field read at all. Otherwise
	 * the fields are read, and the labels still reused when the citations read the same (count + total code length).
	 * Either way at most reuseMs old (author-date labels follow library edits after that).
	 */
	async docLabels(reuseMs = 300_000): Promise<Map<string, string>> {
		const st = await this.docState();
		if (!st.hasDoc) return new Map();
		const style = st.prefs?.styleId ?? "";
		const s = await this.host.call<{ doc: string; fields: string; writes: number }>("doc.signature").catch(() => null);
		const sig = s ? `${s.doc}|${s.fields}|${s.writes}|${style}` : null;
		const c = this.labelCache;
		const now = Date.now();
		if (c && sig && c.sig === sig && now - c.at < reuseMs) return c.labels;
		const fields = await this.readFields();
		const key = `${st.fullName ?? st.name ?? ""}|${fields.length}|${fields.reduce((n, f) => n + f.code.length, 0)}|${style}`;
		if (c && c.key === key && now - c.at < reuseMs) {
			c.sig = sig;
			return c.labels;
		}
		const labels = this.computeLabels(fields, st); // the fields and state just read: reading them again costs Word as much again
		this.labelCache = { key, sig, at: now, labels };
		labels.catch(() => {
			if (this.labelCache?.labels === labels) this.labelCache = null;
		});
		return labels;
	}

	private async computeLabels(fields: DocField[], state: DocState): Promise<Map<string, string>> {
		const d = await this.formatDocument({ probes: true, wantBib: false, fields, state });
		const labels = new Map<string, string>();
		if (!d.out) return labels;
		for (const [id, pid] of d.probeIds) {
			const o = d.out.citations.get(pid);
			const label = o ? tidyLabel(o.plain) : "";
			if (label) labels.set(id, label);
		}
		return labels;
	}

	/** Re-read every Zotero field, re-resolve the items from the library, reformat the whole document and rewrite what changed. */
	async refreshAll(opts: RefreshOptions = {}): Promise<RefreshReport> {
		return opts.merge ? this.refreshMerging(opts) : this.refreshAllInternal(opts);
	}

	/**
	 * A Refresh that also folds touching citations into the first of them (Zotero's merge): one undoable edit, with the
	 * document as it will read after the merge formatted before it opens. Hand-edited citations are asked about first, so
	 * no question waits while the edit is open.
	 */
	private async refreshMerging(opts: RefreshOptions): Promise<RefreshReport> {
		const fields = await this.readFields({ checkTracked: true });
		const runs = mergeRuns(fields);
		if (!runs.length) return this.refreshAllInternal({ ...opts, fields });
		// a merge never takes a hand-edited citation, so the answer still holds for the merged document
		const edited = fields.filter(
			(f): f is ItemField =>
				f.parsed?.kind === "item" && !f.parsed.data.properties.dontUpdate && isHandEdited(f.parsed.data.properties, f.text),
		);
		const onModified = edited.length ? await askModified(edited, opts.onModified) : "keep";
		const startedAt = this.now();
		const st = await this.docState();
		const prefs = st.prefs ? structuredClone(st.prefs) : this.newPrefs();
		const prefsDirty = !st.prefs;
		const gone = new Set<DocField>(runs.flatMap((r) => r.rest));
		const merged = new Map<DocField, CitationData>(runs.map((r) => [r.first, r.data]));
		const planned = fields.flatMap((f): DocField[] => {
			if (gone.has(f)) return [];
			const data = merged.get(f);
			return [data ? { ...f, parsed: { kind: "item", data } } : f];
		});
		return this.editAfterFormatting("Refresh citations", { fields: planned, state: st, prefs }, async (ahead) => {
			const removed = await this.writeMerges(runs);
			const report = await this.refreshAllInternal({ ahead, state: st, prefs, prefsDirty, onModified, startedAt });
			report.merged = removed;
			return report;
		});
	}

	private async refreshAllInternal(opts: InternalRefreshOptions = {}): Promise<RefreshReport> {
		const startedAt = opts.startedAt ?? this.now();
		let pausedMs = 0;
		const mode = opts.mode ?? "refresh";
		// one field read for the whole refresh (each costs Word a few calls per field).
		// Always check tracked changes so fields deleted under Track Changes are excluded (Word skips lookups when a story has no revisions).
		const fields = opts.fields ?? (await this.readFields({ checkTracked: true }));
		const d = await this.formatDocument({ fields, state: opts.state, prefs: opts.prefs });
		const { items, bibls, st, prefs, resolved, docCitations, engineIds, out } = d;
		const docKey = this.docKey(st);
		const unreadable = fields.filter((f) => !f.parsed).map((f) => ({ story: f.story, idx: f.idx, kind: f.kind }));
		const report: RefreshReport = {
			citations: items.length,
			updated: 0,
			bibliographies: bibls.length,
			missing: d.missing,
			style: d.styleId,
			changed: [],
			merged: 0,
			kept: 0,
			...(unreadable.length ? { unreadable } : {}),
		};
		this.onUnreadable?.(unreadable);
		if (!out) {
			// e.g. setStyle on an empty document: still persist the updated preferences once
			if (opts.prefsDirty) await this.writePrefs(prefs, st.prefsXml);
			this.delayedDirtyDocs.delete(docKey);
			return report;
		}

		let applied = false;
		try {
			// citations whose text the user typed into: never overwritten silently.
			// In "edit" mode (Zotero's FORCE_CITATIONS_FALSE), untouched citations are not rewritten so they are not flagged either.
			// what formatting the planned document already reported still has to be written (see editAfterFormatting)
			const ahead = opts.ahead;
			let changedIds = out.changedIds ?? null;
			let bibChanged = out.bibChanged;
			if (ahead) {
				changedIds = changedIds && ahead.changedIds ? new Set([...ahead.changedIds, ...changedIds]) : null;
				bibChanged = ahead.bibChanged || bibChanged ? true : ahead.bibChanged;
			}
			const origItemData = opts.origItemData;
			const touchedIds = opts.touchedIds;
			const edited = items.filter((f, idx) => {
				if (f.parsed.data.properties.dontUpdate) return false;
				if (mode === "edit" && changedIds !== null) {
					const eid = engineIds[idx]!;
					const touched = !!touchedIds?.has(f.parsed.data.citationID) || !!origItemData?.has(f);
					if (
						!changedIds.has(eid) &&
						!touched &&
						!f.tracked &&
						!f.resultTracked &&
						!!f.parsed.data.properties.formattedCitation &&
						!isDelayedFormatted(f.parsed.data.properties.formattedCitation)
					)
						return false;
				}
				return isHandEdited(f.parsed.data.properties, f.text);
			});
			let choice: ModifiedChoice = "keep";
			if (edited.length) {
				const p0 = this.now();
				choice = await askModified(edited, opts.onModified);
				pausedMs += this.now() - p0;
			}
			const editedSet = new Set(edited);
			// the reference list: one the user edited is asked about before it is replaced. "keep": the user said so, now or
			// before; "leave": nobody can be asked, so the text stays and the question stays open
			const lists = new Map<DocField, "keep" | "leave">();
			const listPlain = out.bibliography?.runs.map((r) => r.t).join("") ?? "";
			for (const b of out.bibliography ? bibls : []) {
				const data = b.parsed.data;
				// the editor's Save is the user asking for another list, and so is a Refresh
				if (LIST_KEPT_KEY in data && mode !== "refresh" && !opts.bibCodes?.has(b)) {
					lists.set(b, "keep");
					continue;
				}
				const written = data[LIST_TEXT_KEY];
				const now = listFingerprint(b.text);
				if (typeof written !== "string" || now === null || now === written || now === listFingerprint(listPlain)) continue;
				if (opts.onModified === "overwrite") continue;
				if (this.askKeepList === "leave") lists.set(b, "leave");
				else if (this.askKeepList) {
					const p0 = this.now();
					if (await this.askKeepList()) lists.set(b, "keep");
					pausedMs += this.now() - p0;
				} else {
					const p0 = this.now();
					try {
						const ans = await this.host.call<{ yes?: boolean }>("doc.ask", { message: LIST_QUESTION });
						if (ans?.yes) lists.set(b, "keep");
					} catch (e) {
						// Hosts without doc.ask (mock, Office.js, LibreOffice) leave the edited list untouched.
						if (!/unknown method/i.test(String(e))) throw e;
						lists.set(b, "leave");
					}
					pausedMs += this.now() - p0;
				}
			}

			await this.beginEdit({ name: "Refresh citations" });
			try {
				const writes: Record<string, unknown>[] = [];
				const forceResetText = mode === "style";
				let n = 0;
				for (const f of items) {
					const eid = engineIds[n]!;
					const o = out.citations.get(eid);
					const dc = docCitations[n]!;
					n++;
					if (!o) continue;

					const curData = f.parsed.data;
					const origData = origItemData?.get(f) ?? curData;
					const origProps = origData.properties;
					const isTouched = !!touchedIds?.has(curData.citationID) || !!origItemData?.has(f);
					const wasDelayed = isDelayedFormatted(origProps.formattedCitation);

					// Stage 1 (FORCE_CITATIONS_FALSE): on an incremental session update during insert/edit/delete,
					// skip untouched citations whose formatted text, noteIndex and URIs did not change.
					if (mode === "edit" && changedIds !== null && !changedIds.has(eid) && !isTouched && !f.tracked && !f.resultTracked && !wasDelayed) {
						const uriReplaced = curData.citationItems.some((ci) => !!resolved.get(ci)?.replacedFrom);
						if (!uriReplaced && origProps.noteIndex === dc.noteIndex && !!origProps.formattedCitation) continue;
					}

					const keepEdit = editedSet.has(f) && choice === "keep";
					// hand-edited text stays as it is; the citation still took part in numbering above
					const frozen = !!curData.properties.dontUpdate || keepEdit;
					const custom = curData.properties.custom;
					const shown = custom ? richToRuns(custom) : o.runs;
					const wantRtf = custom ? runsToRtf(shown) : o.rtf;
					const wantPlain = custom ? runsToPlain(shown) : o.plain;
					const textChanged = !frozen && (origProps.formattedCitation !== wantRtf || normFieldText(f.text) !== normFieldText(wantPlain));
					const wasFrozen = !!origProps.dontUpdate;

					// Cold-session Stage 1 (FORCE_CITATIONS_FALSE when no prior formatter session existed, e.g. first
					// insert into an opened Zotero document): skip untouched citations whose visible citation, noteIndex,
					// hand-edit state and URIs are unchanged, without rewriting their embedded itemData.
					if (mode === "edit" && changedIds === null && !isTouched && !f.tracked && !f.resultTracked && !textChanged && !keepEdit && !(wasFrozen && !frozen)) {
						const uriReplaced = curData.citationItems.some((ci) => !!resolved.get(ci)?.replacedFrom);
						if (!uriReplaced && origProps.noteIndex === dc.noteIndex) continue;
					}

					const data = structuredClone(curData) as CitationData;
					if (frozen) {
						data.properties = { ...data.properties, noteIndex: dc.noteIndex, dontUpdate: true };
						if (keepEdit) report.kept = (report.kept ?? 0) + 1;
					} else {
						data.properties = {
							...data.properties,
							formattedCitation: wantRtf,
							plainCitation: wantPlain,
							noteIndex: dc.noteIndex,
						};
					}
					data.schema ??= CITATION_SCHEMA;
					for (let i = 0; i < data.citationItems.length; i++) {
						const ci = data.citationItems[i]!;
						const orig = curData.citationItems[i]!;
						const r = resolved.get(orig);
						if (r?.inLibrary && r.key) {
							const nid = typeof ci.id === "number" ? ci.id : numericId(r.key);
							ci.id = nid;
							ci.itemData = { ...r.csl, id: nid };
							if (r.replacedFrom) ci.uris = [this.uriForItem(r.key, r.groupId)];
						}
					}

					// Stage 2: decouple code writes from visible-result writes (as Zotero's _updateDocument does).
					// jsonEqual ignores object key order so harmless differences in itemData/properties do not rewrite
					// the field code; when it is rewritten, buildItemCode(data) emits the exact same JSON as before.
					const codeChanged = !jsonEqual(origData, data);
					const writeCode = codeChanged || !!f.tracked;
					// tracked changes can live in the field result as well as the code (WordDoc.cs ScanStory), so a
					// tracked non-frozen field rewrites both; an edit that cleared dontUpdate resets any hand-styled text.
					const writeRuns = !frozen && (forceResetText || textChanged || !!f.tracked || !!f.resultTracked || wasFrozen);
					if (!writeCode && !writeRuns) continue;
					writes.push({
						ref: { story: f.story, idx: f.idx, kind: "item", cid: origData.citationID },
						...(writeCode ? { code: buildItemCode(data) } : {}),
						...(writeRuns ? { runs: shown } : {}),
					});
					report.updated++;
					report.changed.push(`item#${f.idx}:${writeCode && writeRuns ? "code+text" : writeCode ? "code" : "text"}`);
				}
				// like Zotero, the document's Bibliography style gets the style's format once (bibliographyStyleHasBeenSet), so the
				// user's own changes to that style are kept afterwards; a style change resets the flag (setStyle)
				const setStyleFormat = !prefs.bibliographyStyleHasBeenSet && !!out.bibliography;
				let styleFormatSent = false;
				const bibCodes = opts.bibCodes;
				for (const b of bibls) {
					if (!out.bibliography) continue;
					const bib = out.bibliography;
					const plain = bib.runs.map((r) => r.t).join("");
					const withStyle = setStyleFormat && !styleFormatSent;
					const newCode = bibCodes?.get(b);
					const held = lists.get(b);
					// what the code is to say: that the list is kept, or what the list now reads like
					const data = { ...b.parsed.data };
					if (held === "keep") data[LIST_KEPT_KEY] = true;
					else if (!held) {
						delete data[LIST_KEPT_KEY];
						const print = listFingerprint(plain);
						if (print) data[LIST_TEXT_KEY] = print;
						else delete data[LIST_TEXT_KEY];
					}
					if (held) report.listKept = true;
					const inWord = parseFieldCode(b.code);
					const writeCode = !!b.tracked || newCode !== undefined || !jsonEqual(inWord?.kind === "bibl" ? inWord.data : null, data);
					const textChanged = normFieldText(plain) !== normFieldText(b.text);
					const writeRuns =
						!held &&
						(textChanged ||
							!!b.tracked ||
							!!b.resultTracked ||
							withStyle ||
							!!opts.forceBib ||
							bibChanged === true ||
							(newCode !== undefined && bibChanged === undefined));
					if (!writeCode && !writeRuns) continue;
					const item: Record<string, unknown> = {
						ref: { story: b.story, idx: b.idx, kind: "bibl" },
						// a code left as old + new by a tracked rewrite is written back as it reads with the changes accepted;
						// saveBibliography's changes are in b.parsed.data, so code and result go in one write
						...(writeCode ? { code: buildBiblCode(data) } : {}),
					};
					if (writeRuns) {
						// every entry left out: the field is emptied rather than left showing the old text
						item.runs = (bib.runs.length ? bib.runs : [{ t: "" }]) as Run[];
						item.format = { hanging: bib.hanging, secondFieldAlign: bib.secondFieldAlign, entrySpacing: bib.entrySpacing };
						if (withStyle) item.styleFormat = bib.styleFormat;
					}
					writes.push(item);
					if (writeRuns && withStyle) styleFormatSent = true;
					report.updated++;
					if (writeRuns) {
						const at = [...plain].findIndex((c, i) => c !== b.text[i]);
						report.changed.push(
							`bibl#${b.idx}: differs at ${at}: ${JSON.stringify(b.text.slice(Math.max(0, at - 10), at + 20))} vs ${JSON.stringify(plain.slice(Math.max(0, at - 10), at + 20))} (len ${b.text.length}/${plain.length})`,
						);
					} else {
						report.changed.push(`bibl#${b.idx}:code`);
					}
				}
				// one call for every rewrite: the add-in finds them all in one walk of the fields (a doc.set each made Word walk
				// the fields from the first one for every citation: seconds over a long document, more in one with footnotes)
				if (writes.length) await this.host.call("doc.setMany", { items: writes });
				applied = true;
				const wantHas = bibls.length > 0;
				if (!st.prefs || opts.prefsDirty || prefs.hasBibliography !== wantHas || styleFormatSent) {
					prefs.hasBibliography = wantHas;
					if (styleFormatSent) prefs.bibliographyStyleHasBeenSet = true;
					await this.writePrefs(prefs, st.prefsXml);
				}
				this.delayedDirtyDocs.delete(docKey);
			} finally {
				await this.host.call("doc.end");
			}
		} catch (e) {
			if (!applied && d.fmt && d.docId) await d.fmt.close(d.docId).catch(() => { });
			throw e;
		}
		const elapsedMs = this.now() - startedAt - pausedMs;
		if (
			elapsedMs > this.delayPromptTimeoutMs &&
			!prefs.delayCitationUpdates &&
			!prefs.dontAskDelayCitationUpdates &&
			!this.delayPromptedDocs.has(docKey)
		) {
			this.delayPromptedDocs.add(docKey);
			report.suggestDelayUpdates = true;
			this.onSuggestDelayUpdates?.(st.name ?? "");
		}
		return report;
	}

	// ---- bibliography editor ---------------------------------------------------------------------------------

	/**
	 * The entries of the document's bibliography as the editor shows them: everything cited plus the uncited items of the
	 * field, in the order the style lists them, with whether each is excluded or has custom text. Null without a bibliography field.
	 */
	async bibliographyEditor(): Promise<BibEditorEntry[] | null> {
		const d = await this.formatDocument({ wantBib: true, sessionSuffix: "#bibed" });
		if (!d.out?.bibliography || d.bibls.length === 0) return null;
		const cited = new Set(d.docCitations.flatMap((c) => c.items.map((i) => i.id)));
		return d.out.bibliography.all.map((e) => {
			const id = e.ids[0] ?? "";
			const csl = [...d.resolved.values()].find((r) => r.cslId === id)?.csl;
			const uris = [...new Set(e.ids.flatMap((i) => d.cslUris.get(i) ?? []))];
			return {
				cslId: id,
				uris: uris.length ? uris : [itemUri(this.uriBase, id)],
				title: String(csl?.title ?? "(untitled)"),
				runs: e.runs,
				defaultRuns: e.defaultRuns,
				cited: e.ids.some((i) => cited.has(i)),
				uncited: e.ids.some((i) => d.uncitedIds.has(i)) && !e.ids.some((i) => cited.has(i)),
				omitted: e.omitted,
				custom: e.custom,
			};
		});
	}

	/** Write the editor's choices into the ZOTERO_BIBL field code(s) (as Zotero stores them) and reformat. */
	async saveBibliography(changes: BibliographyChanges): Promise<RefreshReport> {
		const startedAt = this.now();
		const fields = await this.readFields({ checkTracked: true });
		const bibls = fields.filter((f) => f.parsed?.kind === "bibl");
		if (!bibls.length) throw new Error("The document has no bibliography.");
		const st = await this.docState();
		const prefs = st.prefs ? structuredClone(st.prefs) : this.newPrefs();
		const uris = (l: string[][]) => l.filter((u) => u.length);
		const bibCodes = new Map<DocField, string>();
		// patch the bibliography field(s) in memory so refreshAllInternal writes code and runs in one doc.setMany without a second scan
		const patchedFields = fields.map((f) => {
			if (f.parsed?.kind !== "bibl") return f;
			const orig = f.parsed.data;
			const data: BibliographyData = { ...orig };
			if (changes.omitted) data.omitted = uris(changes.omitted);
			if (changes.uncited) data.uncited = uris(changes.uncited);
			if (changes.custom)
				data.custom = changes.custom.filter((c) => c.uris.length && c.runs.length).map((c) => [c.uris, runsToRtf(c.runs)]);
			const updated: DocField = { ...f, parsed: { kind: "bibl", data } };
			if (!jsonEqual(orig, data)) bibCodes.set(updated, buildBiblCode(data));
			return updated;
		});
		return this.editAfterFormatting("Edit bibliography", { fields: patchedFields, state: st, prefs }, (ahead) =>
			this.refreshAllInternal({
				mode: prefs.delayCitationUpdates ? "refresh" : "edit",
				ahead,
				fields: patchedFields,
				state: st,
				prefs,
				bibCodes,
				startedAt,
			}),
		);
	}

	// ---- opening in zotero-next ------------------------------------------------------------------------------

	reveal(key: string): Promise<{ ok: boolean; started?: boolean; error?: string }> {
		return this.host.call("zn.reveal", { key });
	}

	/** Abstract from the running zotero-next lookup (OpenAlex/Crossref) for an item that has none locally. */
	async lookupAbstract(doi: string): Promise<string> {
		try {
			const r = await this.host.call<any>("zn.lookup", { doi });
			const a = r?.abstract ?? r?.abstractNote ?? r?.detail?.abstract;
			return typeof a === "string" ? a : "";
		} catch {
			return "";
		}
	}
}

/** The doc.insert parameters of an insert somewhere else than at the cursor. */
async function atPosition(at: InsertOptions["at"]): Promise<{ at?: { pos: number } }> {
	const pos = await at?.();
	return pos === undefined ? {} : { at: { pos } };
}

/** What to do with citations the user typed into. Default: keep them. */
async function askModified(edited: ItemField[], on: RefreshOptions["onModified"] = "keep"): Promise<ModifiedChoice> {
	if (typeof on !== "function") return on;
	return on(
		edited.map((f) => ({
			ref: { story: f.story, idx: f.idx },
			citationID: f.parsed.data.citationID,
			was: f.parsed.data.properties.plainCitation ?? "",
			now: f.text,
		})),
	);
}

/** The runs of touching citations in `fields`. Custom, frozen and hand-edited text never merges. */
function mergeRuns(fields: DocField[]): MergeRun[] {
	const mergeable = (f: DocField): f is ItemField =>
		f.parsed?.kind === "item" &&
		!f.parsed.data.properties.dontUpdate &&
		!f.parsed.data.properties.custom &&
		!isHandEdited(f.parsed.data.properties, f.text);
	const runs: MergeRun[] = [];
	let cur: ItemField[] = [];
	const close = () => {
		const [first, ...rest] = cur;
		if (!first || !rest.length) return;
		const data = mergeCitationData(
			first.parsed.data,
			rest.map((r) => r.parsed.data),
		);
		data.properties = prepareForEditing(data.properties);
		runs.push({ first, rest, data });
	};
	for (const f of fields) {
		const last = cur[cur.length - 1];
		const touches =
			!!last && f.story === last.story && f.container === last.container && (f.note ?? 0) === (last.note ?? 0) && f.start <= last.end;
		if (mergeable(f) && touches) cur.push(f);
		else {
			close();
			cur = mergeable(f) ? [f] : [];
		}
	}
	close();
	return runs;
}

/** The citation-engine form of a cited item (the CSL id plus what the cluster says about it). */
function docCitationItem(ci: CitationItem, r: Resolved): DocCitationItem {
	return {
		id: r.cslId,
		locator: ci.locator,
		label: ci.locator ? (ci.label ?? "page") : undefined,
		prefix: ci.prefix,
		suffix: ci.suffix,
		"suppress-author": ci["suppress-author"],
		"author-only": ci["author-only"],
	};
}

/** The answer to doc.insert. idx and note only from a host that found the document as it was at the `expect` signature. */
interface InsertedAt {
	story: DocField["story"];
	idx?: number;
	/** the number of the note made for the citation, 0 in the text */
	note?: number;
}

/**
 * The fields as Word holds them after one was inserted, worked out from the read before it: a second read costs Word
 * seconds in a long document. Undefined when only a read can tell: the host did not say where the field went, or it is a
 * citation and there are others both in the text and in notes, whose order depends on where the note marks are (a
 * bibliography's place changes no citation). Text positions (start, end) stay those of the read.
 */
function withInserted(fields: DocField[], put: InsertedAt, kind: DocField["kind"], code: string, text: string): DocField[] | undefined {
	const { story, idx, note = 0 } = put;
	if (!idx || (kind === "item" && fields.some((f) => f.kind === "item" && f.story !== story))) return undefined;
	const out = fields.map((f): DocField => {
		if (f.story !== story || f.idx < idx) return f;
		return { ...f, idx: f.idx + 1, ...(note && f.note ? { note: f.note + 1 } : {}) };
	});
	const next = out.findIndex((f) => f.story === story && f.idx > idx);
	const field: DocField = { story, idx, kind, code, text, start: 0, end: 0, note, parsed: parseFieldCode(code) };
	out.splice(next < 0 ? out.length : next, 0, field);
	return out;
}

/**
 * As withInserted, after the citation fields[at] became `parts`: its own field holds the first, and the others (shown as
 * `text`) follow it directly, in the same note if it is in one. `first` answers the first doc.insert.
 */
function withSplit(fields: DocField[], at: number, first: InsertedAt, parts: CitationData[], text: string): DocField[] | undefined {
	const cur = fields[at]!;
	if (first.idx !== cur.idx + 1) return undefined;
	return fields.flatMap((f): DocField[] => {
		if (f === cur)
			return parts.map((data, i) => {
				const code = buildItemCode(data);
				return { ...cur, idx: cur.idx + i, code, parsed: parseFieldCode(code), ...(i ? { text, tracked: false } : {}) };
			});
		return [f.story === cur.story && f.idx > cur.idx ? { ...f, idx: f.idx + parts.length - 1 } : f];
	});
}

export interface DocState {
	hasDoc: boolean;
	name?: string;
	fullName?: string;
	prefs: DocPrefs | null;
	/** Raw ZOTERO_PREF XML as read from the document, so writePrefs can skip no-op writes. */
	prefsXml?: string | null;
	readOnly?: boolean;
	trackingLocked?: boolean;
}

interface InternalRefreshOptions extends RefreshOptions {
	/**
	 * "refresh": explicit Refresh (Zotero's FORCE_CITATIONS_REGENERATE) — checks all fields including library itemData.
	 * "style": style or note-type change (Zotero's FORCE_CITATIONS_RESET_TEXT) — forces runs rewrite on non-frozen citations,
	 *   while still skipping unchanged field codes.
	 * "edit": single-citation or bibliography edit (Zotero's FORCE_CITATIONS_FALSE) — updates only changed/touched fields
	 *   and changed bibliographies.
	 */
	mode?: "refresh" | "style" | "edit";
	/** Already-read document fields to reuse instead of scanning Word again. */
	fields?: DocField[];
	/** What the format of the planned document reported before the edit (see editAfterFormatting). */
	ahead?: Ahead;
	/** Already-read document state to reuse instead of calling doc.state again. */
	state?: DocState;
	/** Updated preferences to format with and write once at the end of the refresh. */
	prefs?: DocPrefs;
	/** Caller modified `prefs` (or created them for a new document) and expects them written once. */
	prefsDirty?: boolean;
	/** Citation IDs newly inserted, split or edited by this flow (always inspected in "edit" mode). */
	touchedIds?: Set<string>;
	/** For fields patched in memory before refresh (updateCitation): maps the patched DocField to what Word currently holds. */
	origItemData?: Map<DocField, CitationData>;
	/** For bibliography fields patched in memory (saveBibliography): maps the DocField to the new field code to write into Word. */
	bibCodes?: Map<DocField, string>;
	/** Force rewriting the bibliography's visible runs (style change, or newly created bibliography). */
	forceBib?: boolean;
	/** Timestamp captured at the start of an operation that did Word COM work before calling refreshAllInternal. */
	startedAt?: number;
}

interface DocFormat {
	fields: DocField[];
	items: (DocField & { parsed: { kind: "item"; data: CitationData } })[];
	bibls: (DocField & { parsed: { kind: "bibl"; data: BibliographyData } })[];
	st: DocState;
	prefs: DocPrefs;
	styleId: string;
	missing: string[];
	resolved: Map<CitationItem, Resolved>;
	docCitations: DocCitation[];
	engineIds: string[];
	probeIds: Map<string, string>;
	/** CSL id -> the item URIs the document uses for it (citations and uncited list) */
	cslUris: Map<string, string[]>;
	/** CSL ids listed as uncited in the bibliography field(s) */
	uncitedIds: Set<string>;
	docId: string | null;
	fmt: AppFormatter | null;
	out: FormatResult | null;
}

/** "(Smith et al., 2020)" -> "Smith et al., 2020"; numeric labels ("[3]", "3.", "(3)") stay as the style renders them. */
export function tidyLabel(plain: string): string {
	const t = plain.replace(/\s+/g, " ").trim();
	if (/^[[(]?\d+(?:\s*[,–—-]\s*\d+)*[\])]?\.?$/u.test(t)) return t;
	const m = /^\((.*)\)$/s.exec(t);
	return m && !m[1]!.includes("(") ? m[1]!.trim() : t;
}

export interface PopupItemView extends CitedItemView {
	/** CSL id of the item in the document's formatting pass: the key of docLabels() */
	cslId: string | null;
	/** only the embedded copy has been read so far: library status, reference and abstract are still loading */
	pending?: boolean;
	/** the item's full reference in the document's style (styled runs) */
	reference: Run[];
	/** nothing to show: not in the library and no embedded copy */
	missing: boolean;
}
export interface PopupCitation {
	citationID: string;
	items: PopupItemView[];
}

export function viewOfCitationItem(ci: CitationItem, r: Resolved | undefined): CitedItemView {
	const csl = (r?.csl ?? ci.itemData ?? {}) as CslItem;
	const d = r?.data;
	return {
		key: r?.key ?? null,
		inLibrary: !!r?.inLibrary && !r?.trashed,
		trashed: !!r?.trashed,
		title: String(csl.title ?? "(untitled)"),
		authors: authorsOf(csl),
		year: issuedYear(csl),
		journal: String(csl["container-title"] ?? csl.publisher ?? ""),
		abstract: String(d?.abstractNote ?? csl.abstract ?? ""),
		doi: String(csl.DOI ?? ""),
		itemType: String(d?.itemType ?? csl.type ?? ""),
		locator: ci.locator ?? "",
		prefix: ci.prefix ?? "",
		suffix: ci.suffix ?? "",
	};
}

/** A bibliography entry formatted on its own carries the number of a one-item list ("1. ", "[1] "); drop it. */
export function stripNumberLabel(runs: Run[]): Run[] {
	const out = runs.map((r) => ({ ...r }));
	const first = out[0];
	if (first) {
		first.t = first.t.replace(/^\s*(?:\[\d+\]|\(\d+\)|\d{1,3}[.)])\s+/u, "");
		if (!first.t) out.shift();
	}
	return out;
}

/** Fallback reference when no style could be loaded: authors. Title. Journal Year. */
export function plainReference(v: { authors: string; title: string; journal: string; year: string }): string {
	return [v.authors, v.title, [v.journal, v.year].filter(Boolean).join(" ")].filter(Boolean).join(". ").replace(/\.\.+/g, ".") + ".";
}

/** A library row as the add-in returns it (groupId: the zotero.org group of a group-library item, else null). */
export interface LibraryHit {
	data: ZoteroItemData;
	trashed: boolean;
	itemKey: string;
	groupId: number | null;
}

export interface Resolved {
	cslId: string;
	csl: CslItem;
	key: string | null;
	inLibrary: boolean;
	trashed: boolean;
	data?: ZoteroItemData;
	replacedFrom?: string;
	groupId?: number | null;
}

export { uriToKey };
