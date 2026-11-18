// Zotero.Translate (Search / Web / Import / Export) and Zotero.Translators, over Zinc's own translation features.
//
// Zotero runs translators inside the page or in a hidden browser and hands the plugin Zotero.Item objects. Zinc's core already does the
// work behind HTTP routes, so these classes translate the plugin-facing API into those routes:
//   Search  -> POST /add/identifier            (DOI, ISBN, PMID, PMCID, arXiv; the core's own lookup, not Zotero search translators)
//   Web     -> POST /translate/web (+ /web/select) (the core fetches the URL itself; a document passed in only supplies its URL)
//   Import  -> POST /translate/import          (native importers first, then Zotero import translators)
//   Export  -> POST /translate/export          (Zotero export translators; items must be saved in the library)
//   Translators -> GET /translate/{import,export}-formats?all=1 (the core lists import and export translators only)
// Everything that cannot be done through those routes rejects with an error that says so. See the README of core/src/translate.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import type { ItemDetail } from "../../../../core/src/api-types";
import type { PluginHostServices } from "../contract";
import { createFsScope, type FsScope } from "./fs-scope";
import type { Model } from "./model";

// ---------------------------------------------------------------- translators

/** Zotero's translatorType bits */
export const TRANSLATOR_TYPES = { import: 1, export: 2, web: 4, search: 8 } as const;
type TypeName = keyof typeof TRANSLATOR_TYPES;

/** Stand-ins for what the core does by itself. They are real translator objects to a plugin (they can be passed to setTranslator). */
export const ZINC_SEARCH_TRANSLATOR_ID = "9a1c2e51-5a69-4e6e-8000-000000000008";
export const ZINC_WEB_TRANSLATOR_ID = "9a1c2e51-5a69-4e6e-8000-000000000004";
export const ZINC_IMPORT_TRANSLATOR_ID = "9a1c2e51-5a69-4e6e-8000-000000000001";

const unsupported = (what: string, why: string) => new Error(`${what} is not supported in Zinc: ${why}`);

interface FormatEntry {
	id: string;
	label: string;
	extension: string;
	native?: string;
}

export class Translator {
	translatorID: string;
	label: string;
	creator = "";
	target: string | null;
	minVersion = "5.0.0";
	maxVersion = "";
	priority = 100;
	translatorType: number;
	browserSupport = "gcsibv";
	lastUpdated = "";
	inRepository = true;
	cacheCode = false;
	configOptions: Record<string, unknown> = {};
	displayOptions: Record<string, unknown> = {};
	hiddenPrefs: Record<string, unknown> = {};
	/** the translator is Zinc's own entry point (see the ZINC_*_ID constants), not a file of Zotero's translators */
	synthetic: boolean;
	/** id of the core importer/exporter that handles this format natively, when there is one */
	native?: string;
	constructor(init: { id: string; label: string; type: number; target?: string | null; synthetic?: boolean; native?: string }) {
		this.translatorID = init.id;
		this.label = init.label;
		this.translatorType = init.type;
		this.target = init.target ?? null;
		this.synthetic = !!init.synthetic;
		this.native = init.native;
	}
	getCode(): Promise<string> {
		return Promise.reject(unsupported("Translator.getCode", "translators run inside Zinc's core, their code is not handed to plugins"));
	}
	hasFlag(): boolean {
		return false;
	}
	get type(): number {
		return this.translatorType;
	}
}

const SYNTHETIC = [
	new Translator({ id: ZINC_SEARCH_TRANSLATOR_ID, label: "Zinc identifier lookup", type: 8, synthetic: true }),
	new Translator({ id: ZINC_WEB_TRANSLATOR_ID, label: "Zinc web translators", type: 4, target: ".", synthetic: true }),
	new Translator({ id: ZINC_IMPORT_TRANSLATOR_ID, label: "Zinc import (detect the format)", type: 1, synthetic: true }),
];

function typeBit(type: unknown): number {
	if (typeof type === "number") return type;
	const bit = TRANSLATOR_TYPES[String(type) as TypeName];
	if (!bit) throw new Error(`Unknown translator type: ${String(type)}`);
	return bit;
}

export interface TranslatorsApi {
	init(): Promise<void>;
	reinit(): Promise<void>;
	get(id: string): Promise<Translator | false>;
	getAll(): Promise<Translator[]>;
	getAllForType(type: TypeName | number): Promise<Translator[]>;
	getCodeForTranslator(): Promise<never>;
	/** the web translators are chosen by the core from the URL; there is no list to match against */
	getWebTranslatorsForLocation(): Promise<[Translator[], Translator[]]>;
}

export function createTranslators(host: PluginHostServices): TranslatorsApi {
	let cache: Promise<Translator[]> | null = null;
	const load = (): Promise<Translator[]> => {
		cache ??= (async () => {
			const [imports, exports] = await Promise.all([
				host.request<FormatEntry[]>("GET", "/translate/import-formats?all=1"),
				host.request<FormatEntry[]>("GET", "/translate/export-formats?all=1"),
			]);
			const byId = new Map<string, Translator>();
			for (const [list, bit] of [
				[imports, TRANSLATOR_TYPES.import],
				[exports, TRANSLATOR_TYPES.export],
			] as const) {
				for (const f of list) {
					const t =
						byId.get(f.id) ??
						new Translator({ id: f.id, label: f.label, type: 0, target: f.extension || null, native: f.native });
					t.translatorType |= bit;
					byId.set(f.id, t);
				}
			}
			return [...SYNTHETIC, ...byId.values()];
		})().catch((e) => {
			cache = null;
			throw e;
		});
		return cache;
	};
	return {
		init: async () => void (await load()),
		reinit: async () => {
			cache = null;
			await load();
		},
		async get(id) {
			return (await load()).find((t) => t.translatorID === id) ?? false;
		},
		getAll: load,
		async getAllForType(type) {
			const bit = typeBit(type);
			return (await load()).filter((t) => t.translatorType & bit);
		},
		getCodeForTranslator: () =>
			Promise.reject(unsupported("Zotero.Translators.getCodeForTranslator", "translators run inside Zinc's core")),
		getWebTranslatorsForLocation: async () => [[SYNTHETIC[1]!], []],
	};
}

// ---------------------------------------------------------------- shared pieces

export interface TranslateDeps {
	host: PluginHostServices;
	model: Model;
	translators: TranslatorsApi;
	/** the notifier's fire: items a translation saved are announced as "add" (like Zotero does) */
	notify: (event: string, type: string, ids: (string | number)[], extra?: Record<string, unknown>) => unknown;
	scope?: FsScope;
}

export interface TranslateOptions {
	libraryID?: number | false;
	collections?: (number | string)[];
	saveAttachments?: boolean;
	[k: string]: unknown;
}

type Handler = (...args: any[]) => unknown;
type Item = any;

const errMsg = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A plain translator-style item: the stored data without the fields only a saved item has. */
function itemJson(d: ItemDetail["data"]): Record<string, unknown> {
	const {
		key: _k,
		version: _v,
		dateAdded: _a,
		dateModified: _m,
		collections: _c,
		relations: _r,
		deleted: _d,
		parentItem: _p,
		...rest
	} = d as unknown as Record<string, unknown>;
	return { ...rest, tags: rest.tags ?? [], notes: [], attachments: [], seeAlso: [] };
}

function normalise(
	options: unknown,
	legacy: unknown[],
): Required<Pick<TranslateOptions, "libraryID" | "saveAttachments">> & {
	collections: (number | string)[];
} {
	let o: TranslateOptions;
	if (options && typeof options === "object") o = options as TranslateOptions;
	else
		o = {
			libraryID: options as number | false | undefined,
			saveAttachments: legacy[0] as boolean | undefined,
			collections: legacy[1] as any,
		};
	return {
		libraryID: o.libraryID === false ? false : typeof o.libraryID === "number" ? o.libraryID : 1,
		saveAttachments: o.saveAttachments !== false,
		collections: Array.isArray(o.collections) ? o.collections : [],
	};
}

abstract class TranslateBase {
	/** which translators this kind of translation can use */
	abstract readonly _kind: TypeName;
	_handlers: Record<string, Handler[]> = {};
	_candidates: string[] = [];
	_translator: Translator | null = null;
	_aborted = false;
	protected d: TranslateDeps;
	constructor(d: TranslateDeps) {
		this.d = d;
	}

	setHandler(type: string, handler: Handler): void {
		(this._handlers[type] ??= []).push(handler);
	}
	removeHandler(type: string, handler: Handler): void {
		const l = this._handlers[type];
		if (l) this._handlers[type] = l.filter((h) => h !== handler);
	}
	clearHandlers(type: string): void {
		delete this._handlers[type];
	}
	/** call the handlers of `type` with the translate object first (as Zotero does); a handler that throws is logged, not propagated */
	async _runHandler(type: string, ...args: unknown[]): Promise<void> {
		for (const h of [...(this._handlers[type] ?? [])]) {
			try {
				await h(this, ...args);
			} catch (e) {
				this.d.host.log("warn", `Zotero.Translate ${type} handler threw: ${String((e as Error)?.stack ?? e)}`);
			}
		}
	}

	/** accepts a translator, its id, or an array of either (what getTranslators returned); resolved when translate() runs */
	setTranslator(translator: unknown): boolean {
		const list = Array.isArray(translator) ? translator : [translator];
		const ids = list
			.map((t) => (typeof t === "string" ? t : (t as { translatorID?: unknown } | null)?.translatorID))
			.filter((x): x is string => typeof x === "string" && !!x);
		this._candidates = ids;
		this._translator = null;
		return ids.length > 0;
	}
	setTranslators(translators: unknown): boolean {
		return this.setTranslator(translators);
	}
	/** the translator chosen: the first candidate that exists and fits this kind of translation */
	protected async pickTranslator(fallbackId: string | null): Promise<Translator> {
		const bit = TRANSLATOR_TYPES[this._kind];
		const ids = this._candidates.length ? this._candidates : fallbackId ? [fallbackId] : [];
		for (const id of ids) {
			const t = await this.d.translators.get(id);
			if (t && t.translatorType & bit) return (this._translator = t);
		}
		throw new Error(
			ids.length
				? `No ${this._kind} translator with id ${ids.join(", ")} is available in Zinc`
				: `No translator set: call setTranslator() with one of the translators getTranslators() returned`,
		);
	}
	abstract getTranslators(): Promise<Translator[]>;
	protected abstract run(opts: ReturnType<typeof normalise>): Promise<unknown>;

	abort(): void {
		this._aborted = true;
	}
	cancel = () => this.abort();
	getProgress(): number | null {
		return null;
	}
	/** progress, debug messages: nothing to report, the core logs its own */
	setDocument(_doc: unknown): void {
		throw unsupported(`Zotero.Translate.${this._kind}.setDocument`, "only a web translation takes a page");
	}

	translate(options?: unknown, ...legacy: unknown[]): Promise<unknown> {
		const opts = normalise(options, legacy);
		return (async () => {
			try {
				const result = await this.run(opts);
				if (this._aborted) throw new Error("Translation was aborted");
				await this._runHandler("done", true);
				return result;
			} catch (e) {
				const err = e instanceof Error ? e : new Error(String(e));
				if (this._handlers.error?.length) await this._runHandler("error", err);
				else this.d.host.log("warn", `Zotero.Translate.${this._kind}: ${err.message}`);
				await this._runHandler("done", false);
				throw err;
			}
		})();
	}

	// ---- saving helpers shared by Search / Web / Import

	/** collection ids (or keys) -> core keys; the first goes to the core, the rest are added through the items */
	protected collectionKeys(collections: (number | string)[]): string[] {
		return collections.map((c) => {
			if (typeof c === "string") return c;
			const col = this.d.model.Collections.get(c);
			if (!col || Array.isArray(col)) throw new Error(`Collection ${c} not found`);
			return col.key as string;
		});
	}
	/** the libraries the saving routes can write to: My Library, or the one a collection belongs to */
	protected async toItems(keys: string[], libraryID: number, extraCollections: string[], announce: boolean): Promise<Item[]> {
		const items: Item[] = [];
		for (const key of keys) {
			const it = await this.d.model.Items.getByLibraryAndKeyAsync(libraryID, key);
			if (!it) throw new Error(`Saved item ${key} could not be read back`);
			let changed = false;
			for (const c of extraCollections) changed = it.addToCollection(c) || changed;
			if (changed) await it.saveTx({ skipNotifier: true });
			items.push(it);
		}
		if (announce && items.length)
			this.d.notify(
				"add",
				"item",
				items.map((i) => i._id),
			);
		return items;
	}
	protected async emitItems(items: Item[]): Promise<void> {
		for (const it of items) await this._runHandler("itemDone", it, it.toJSON?.() ?? it);
	}
}

// ---------------------------------------------------------------- Search

/** "10.1/abc" / "DOI: ..." / PMID / PMCID / arXiv / ISBN values of an identifier object or a search item, as text the core parses */
function identifierTokens(src: Record<string, unknown>): string[] {
	const get = (...names: string[]) => {
		for (const n of names) {
			for (const k of Object.keys(src)) if (k.toLowerCase() === n.toLowerCase() && src[k]) return src[k];
		}
		return undefined;
	};
	const out: string[] = [];
	const str = (v: unknown) => (typeof v === "string" || typeof v === "number" ? String(v).trim() : "");
	const doi = str(get("DOI"));
	if (doi) out.push(doi);
	const pmid = str(get("PMID"));
	if (pmid) out.push(`PMID: ${pmid}`);
	const pmcid = str(get("PMCID"));
	if (pmcid) out.push(/^pmc/i.test(pmcid) ? pmcid : `PMC${pmcid}`);
	const arxiv = str(get("arXiv", "arXivID", "arxivId"));
	if (arxiv) out.push(`arXiv: ${arxiv.replace(/^arxiv\s*:\s*/i, "")}`);
	const isbn = get("ISBN");
	for (const i of (Array.isArray(isbn) ? isbn.map(str) : str(isbn).split(/[\s,;]+/)).filter(Boolean)) out.push(`ISBN: ${i}`);
	return out;
}

interface AddResult {
	added: ItemDetail[];
	failed: { id: string; error: string }[];
	existing: { id: string; key: string }[];
}

export class SearchTranslate extends TranslateBase {
	readonly _kind = "search" as const;
	_search: Record<string, unknown> | null = null;
	_identifiers: Record<string, unknown>[] = [];
	/** keys of items that were already in the library when translate() ran (a lookup does not create a second copy) */
	existing: string[] = [];

	/** an identifier object ({DOI}, {ISBN}, {PMID}, {arXiv}, ...) or an array of them */
	setIdentifier(identifier: unknown): void {
		this._identifiers = (Array.isArray(identifier) ? identifier : [identifier]).filter(
			(x): x is Record<string, unknown> => !!x && typeof x === "object",
		);
		this._search = null;
	}
	/** an item (translator JSON or Zotero.Item.toJSON()) whose identifiers are looked up; a title-only search is not supported */
	setSearch(item: unknown): void {
		if (!item || typeof item !== "object") throw new TypeError("setSearch needs an item object");
		const o = item as Record<string, unknown>;
		this._search = typeof (o as { toJSON?: unknown }).toJSON === "function" ? ((o as any).toJSON() as Record<string, unknown>) : o;
		this._identifiers = [];
	}
	private tokens(): string[] {
		return [...(this._search ? [this._search] : this._identifiers)].flatMap(identifierTokens);
	}
	async getTranslators(): Promise<Translator[]> {
		const found = this.tokens().length > 0 ? [SYNTHETIC[0]!] : [];
		await this._runHandler("translators", found);
		return found;
	}
	protected async run(opts: ReturnType<typeof normalise>): Promise<unknown> {
		const tokens = this.tokens();
		if (!tokens.length)
			throw unsupported(
				"This search",
				"only DOI, ISBN, PMID, PMCID and arXiv identifiers can be looked up (title and author searches have no translator)",
			);
		await this.pickTranslator(ZINC_SEARCH_TRANSLATOR_ID);
		const lib = opts.libraryID === false ? 1 : opts.libraryID;
		const [first, ...more] = this.collectionKeys(opts.collections);
		const req = this.d.host.request.bind(this.d.host);
		const failures: string[] = [];
		this.existing = [];
		// one identifier at a time in the order given: a search returns the first record it finds, as Zotero's does
		for (const text of tokens) {
			if (this._aborted) break;
			if (opts.libraryID === false) {
				// metadata only (what Zotero returns for libraryID false): the core's read-only lookup, nothing is saved
				let l: { found: { id: string; data: Record<string, unknown> }[]; failed: { id: string; error: string }[] };
				try {
					l = await req("POST", "/add/lookup", { text });
				} catch (e) {
					failures.push(`${text}: ${errMsg(e)}`);
					continue;
				}
				const rec = l.found[0];
				if (!rec) {
					failures.push(...l.failed.map((f) => `${f.id}: ${f.error}`));
					continue;
				}
				const json = itemJson(rec.data as unknown as ItemDetail["data"]);
				await this._runHandler("itemDone", json, json);
				return [json];
			}
			let r: AddResult;
			try {
				r = await req<AddResult>("POST", "/add/identifier", {
					text,
					collectionKey: first,
					autoTag: false,
					...(lib !== 1 ? { library: lib } : {}),
				});
			} catch (e) {
				failures.push(`${text}: ${errMsg(e)}`);
				continue;
			}
			const hit = r.added[0] ?? undefined;
			const existingKey = r.existing[0]?.key;
			if (!hit && !existingKey) {
				failures.push(...r.failed.map((f) => `${f.id}: ${f.error}`));
				continue;
			}
			const key = hit ? hit.data.key : (existingKey as string);
			if (!hit) this.existing.push(key);
			if (hit && opts.saveAttachments)
				this.d.host.log("debug", "Zotero.Translate.Search: attachments are not downloaded by the core's lookup");
			const items = await this.toItems([key], lib, more, !!hit);
			await this.emitItems(items);
			return items;
		}
		throw new Error(failures.length ? `No record found. ${failures.join("; ")}` : "No record found for these identifiers");
	}
}

// ---------------------------------------------------------------- Web

interface WebSaved {
	items: { key: string; title: string; itemType: string }[];
	translator?: string | null;
}
interface WebChoices {
	choices: { session: string; url: string; items: { key: string; title: string; checked?: boolean }[] };
}

export class WebTranslate extends TranslateBase {
	readonly _kind = "web" as const;
	_url: string | null = null;
	/** a URL, or an object with `href` / `spec` (a Location, nsIURI) */
	setLocation(url: unknown, _rootURL?: unknown): void {
		const s = typeof url === "string" ? url : ((url as { href?: string; spec?: string } | null)?.href ?? (url as any)?.spec);
		if (typeof s !== "string" || !/^https?:\/\//i.test(s)) throw new Error("Zotero.Translate.Web.setLocation needs an http(s) URL");
		this._url = s;
	}
	/** only the page's address is used: the core fetches the page itself and runs its own translators on it */
	override setDocument(doc: unknown): void {
		const d = doc as { location?: { href?: string }; documentURI?: string; URL?: string } | null;
		const url = d?.location?.href ?? d?.documentURI ?? d?.URL;
		if (!url) throw new Error("Zotero.Translate.Web.setDocument: the document has no URL");
		this.setLocation(url);
	}
	setCookieSandbox(): void {}
	setBrowser(): void {
		throw unsupported("Zotero.Translate.Web.setBrowser", "Zinc has no hidden browser; use setLocation(url)");
	}
	async getTranslators(): Promise<Translator[]> {
		const found = this._url ? [SYNTHETIC[1]!] : [];
		await this._runHandler("translators", found);
		return found;
	}
	protected async run(opts: ReturnType<typeof normalise>): Promise<unknown> {
		if (!this._url) throw new Error("Zotero.Translate.Web: no page set (setLocation or setDocument)");
		await this.pickTranslator(ZINC_WEB_TRANSLATOR_ID);
		if (typeof opts.libraryID === "number" && opts.libraryID !== 1)
			throw unsupported(
				"Saving a web page into a group library",
				"the core's web route saves into My Library or the collection given",
			);
		// metadata only (libraryID false) would mean saving, then deleting: the core's web route always saves, so refuse instead of
		// leaving items in the Trash (they would sync to Zotero)
		if (opts.libraryID === false)
			throw unsupported(
				"Zotero.Translate.Web with libraryID: false",
				"the core's web translation always saves the items; use Translate.Search with an identifier for metadata only",
			);
		const keys = this.collectionKeys(opts.collections);
		const [first, ...more] = keys;
		const temp = false;
		const attachments = !temp && opts.saveAttachments;
		const req = this.d.host.request.bind(this.d.host);
		let res = await req<WebSaved | WebChoices>("POST", "/translate/web", {
			url: this._url,
			collectionKey: temp ? undefined : first,
			attachments,
		});
		if ("choices" in res) {
			const { session, items } = res.choices;
			const chosen = await this.select(items);
			if (!chosen.length) return [];
			res = await req<WebSaved>("POST", "/translate/web/select", {
				session,
				keys: chosen,
				collectionKey: temp ? undefined : first,
				attachments,
			});
		}
		const savedKeys = res.items.map((i) => i.key);
		if (temp) {
			const out: Record<string, unknown>[] = [];
			for (const key of savedKeys) {
				const detail = await req<ItemDetail>("GET", `/items/${key}`);
				await req("PATCH", `/items/${key}`, { data: { deleted: 1 } });
				const json = itemJson(detail.data);
				out.push(json);
				await this._runHandler("itemDone", json, json);
			}
			return out;
		}
		const items = await this.toItems(savedKeys, 1, more, true);
		await this.emitItems(items);
		return items;
	}
	/** a multi-item page: the "select" handler gets {key: title} and answers through the callback (all items when there is no handler) */
	private async select(list: { key: string; title: string; checked?: boolean }[]): Promise<string[]> {
		if (!this._handlers.select?.length) return list.map((i) => i.key);
		const offered = Object.fromEntries(list.map((i) => [i.key, i.title]));
		const answer = await new Promise<unknown>((resolve) => {
			let done = false;
			const callback = (selected: unknown) => {
				if (!done) {
					done = true;
					resolve(selected);
				}
			};
			void this._runHandler("select", offered, callback).then(() => callback(undefined));
		});
		// a handler that returned without calling back means "all", as Zotero's default selection does; false / {} means cancel
		if (answer === undefined) return list.map((i) => i.key);
		if (!answer) return [];
		const keys = Array.isArray(answer) ? answer.map(String) : Object.keys(answer as object);
		return keys.filter((k) => k in offered);
	}
}

// ---------------------------------------------------------------- Import

interface ImportResult {
	created: number;
	skipped: number;
	errors: string[];
	collectionKey: string | null;
	format: string;
	translator?: string;
	itemKeys?: string[];
	collections?: number;
}

function decode(bytes: Uint8Array): string {
	if (bytes[0] === 0xff && bytes[1] === 0xfe) return new TextDecoder("utf-16le").decode(bytes.subarray(2));
	if (bytes[0] === 0xfe && bytes[1] === 0xff) return new TextDecoder("utf-16be").decode(bytes.subarray(2));
	return new TextDecoder("utf-8").decode(bytes).replace(/^﻿/, "");
}

export class ImportTranslate extends TranslateBase {
	readonly _kind = "import" as const;
	_string: string | null = null;
	_location: unknown = null;
	/** how many items the importer left out because the library already has them (same DOI) */
	skipped = 0;
	/** errors the importer reported for single items */
	errors: string[] = [];
	setString(text: string): void {
		this._string = String(text);
		this._location = null;
	}
	/** a file the plugin may read (its own folders and Zinc's scratch folders; see fs-scope.ts) */
	setLocation(file: unknown): void {
		this._location = file;
		this._string = null;
	}
	async getTranslators(): Promise<Translator[]> {
		// the core detects the format by itself; its detection is not exposed per translator
		const found = this._string !== null || this._location ? [SYNTHETIC[2]!] : [];
		await this._runHandler("translators", found);
		return found;
	}
	protected async run(opts: ReturnType<typeof normalise>): Promise<unknown> {
		const scope = this.d.scope ?? createFsScope(this.d.host);
		let text = this._string;
		if (text === null && this._location) text = decode(readFileSync(scope.read(this._location)));
		if (text === null) throw new Error("Zotero.Translate.Import: nothing to import (setString or setLocation)");
		const t = await this.pickTranslator(ZINC_IMPORT_TRANSLATOR_ID);
		if (opts.libraryID === false)
			throw unsupported("An import that does not save", "the core's import always writes the items to the library");
		if (opts.libraryID !== 1)
			throw unsupported("Importing into a group library", "the core's import route saves into My Library or the collection given");
		const [first, ...more] = this.collectionKeys(opts.collections);
		const r = await this.d.host.request<ImportResult>("POST", "/translate/import", {
			text,
			translatorID: t.synthetic ? undefined : t.translatorID,
			collectionKey: first,
			collectionName: null,
		});
		this.skipped = r.skipped;
		this.errors = r.errors;
		if (r.created === 0 && r.errors.length) throw new Error(`Import failed: ${r.errors.join("; ")}`);
		if (r.collections) await this.d.model.loadCollections(1);
		const items = await this.toItems(r.itemKeys ?? [], 1, more, true);
		await this.emitItems(items);
		return items;
	}
}

// ---------------------------------------------------------------- Export

interface ExportResult {
	filename: string;
	contentType: string;
	text: string;
	count: number;
}

export class ExportTranslate extends TranslateBase {
	readonly _kind = "export" as const;
	_items: Item[] | null = null;
	_collection: { key?: string } | null = null;
	_libraryID: number | null = null;
	_location: unknown = null;
	_displayOptions: Record<string, boolean> = {};
	/** the exported text, set once translate() is done */
	string: string | null = null;
	/** a suggested file name from the core ("My Library.bib") */
	filename: string | null = null;

	/** Zotero.Item objects that are saved in the library (the core exports by key) */
	setItems(items: unknown[]): void {
		this._items = [...items];
		this._collection = null;
		this._libraryID = null;
	}
	setCollection(collection: unknown): void {
		this._collection = collection as { key?: string };
		this._items = null;
		this._libraryID = null;
	}
	/** the whole library (only My Library is supported) */
	setLibraryID(id: number): void {
		this._libraryID = id;
		this._items = null;
		this._collection = null;
	}
	setSearch(): void {
		throw unsupported("Zotero.Translate.Export.setSearch", "export items or a collection instead");
	}
	setDisplayOptions(options: Record<string, boolean>): void {
		this._displayOptions = { ...options };
	}
	/** where the text goes (a file the plugin may write: Zinc's scratch folders); without it, read `string` */
	setLocation(file: unknown): void {
		this._location = file;
	}
	async getTranslators(): Promise<Translator[]> {
		const found = await this.d.translators.getAllForType("export");
		await this._runHandler("translators", found);
		return found;
	}
	protected async run(_opts: ReturnType<typeof normalise>): Promise<unknown> {
		const t = await this.pickTranslator(null);
		if (t.synthetic) throw new Error("This is not an export translator");
		const body: Record<string, unknown> = { translatorID: t.translatorID, includeNotes: true, displayOptions: this._displayOptions };
		if (this._items) {
			const keys = this._items.map((i) => i?.key as string | undefined);
			if (keys.some((k) => !k))
				throw unsupported("Exporting an unsaved item", "the core exports items that are saved in the library");
			if (!keys.length) throw new Error("Zotero.Translate.Export: no items to export");
			body.keys = keys;
		} else if (this._collection) {
			if (!this._collection.key) throw new Error("Zotero.Translate.Export.setCollection: the collection is not saved");
			body.collectionKey = this._collection.key;
		} else if (this._libraryID !== null && this._libraryID !== 1) {
			throw unsupported("Exporting a group library", "the core's export route covers My Library, a collection or a list of items");
		} else if (this._libraryID === null)
			throw new Error("Zotero.Translate.Export: nothing to export (setItems, setCollection or setLibraryID)");
		const r = await this.d.host.request<ExportResult>("POST", "/translate/export", body);
		this.string = r.text;
		this.filename = r.filename;
		if (this._location) {
			const path = (this.d.scope ?? createFsScope(this.d.host)).write(this._location);
			mkdirSync(dirname(path), { recursive: true });
			writeFileSync(path, r.text);
		}
		return r.text;
	}
}

export interface ZoteroTranslate {
	Search: new () => SearchTranslate;
	Web: new () => WebTranslate;
	Import: new () => ImportTranslate;
	Export: new () => ExportTranslate;
	/** Zotero.Translate.ItemSaver and ItemGetter are internals of Zotero's own translation (not here) */
	ItemSaver: undefined;
	ItemGetter: undefined;
}

export function createTranslate(d: TranslateDeps): ZoteroTranslate {
	const deps = { ...d, scope: d.scope ?? createFsScope(d.host) };
	return {
		Search: class extends SearchTranslate {
			constructor() {
				super(deps);
			}
		},
		Web: class extends WebTranslate {
			constructor() {
				super(deps);
			}
		},
		Import: class extends ImportTranslate {
			constructor() {
				super(deps);
			}
		},
		Export: class extends ExportTranslate {
			constructor() {
				super(deps);
			}
		},
		ItemSaver: undefined,
		ItemGetter: undefined,
	};
}
