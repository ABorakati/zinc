// The object model behind Zotero.Items / Zotero.Item / Zotero.Collections / Zotero.Collection / Zotero.Search.
//
// Zinc's core addresses items by 8-char key and returns JSON; Zotero plugins use numeric ids and synchronous getters. So this layer
// keeps a session cache: every key it sees gets a synthetic numeric id (stable for the session, NOT the id in Zotero's database),
// and Zotero.Items.get(id) answers from the cache. Objects come in three levels:
//   "row"  from a list row (title, creators/tags when the list asked, a few fields): getField works for those only
//   "full" from GET /items/:key (all fields, children, collections, tags): what `await item.loadAllData()` / Items.getAsync give
//   "new"  not saved yet (new Zotero.Item("book")): saveTx creates it through POST /items
// The cache fills from rows the UI shows (zoteroInternals.itemFromRow), Items.getAll, Search, Collection.getChildItems and detail loads;
// call internals.preload() to fill it with a library's top-level items. Items.get(id) of anything else is false, as for an unloaded id.
import type { ChildSummary, Creator, ItemDetail, ZoteroItemData } from "../../../../core/src/api-types";
import type { ItemRow, Library } from "../../contracts";
import type { PluginHostServices } from "../contract";
import type { SchemaApi } from "./schema";
import type { createNotifier } from "./notifier";

type Data = ZoteroItemData;
type Fire = ReturnType<typeof createNotifier>["fire"];
export interface SaveOptions {
	skipNotifier?: boolean;
	skipDateModifiedUpdate?: boolean;
	skipSelect?: boolean;
	/** Zotero 10: label for the undo history; Zinc has no undo history, so it is accepted and ignored */
	undoAction?: string;
	[k: string]: unknown;
}
export interface ZCreator {
	firstName: string;
	lastName: string;
	fieldMode: 0 | 1;
	creatorTypeID: number | false;
	creatorType: string;
}
type Level = "new" | "row" | "full";

const PAGE = 500;
const ROW_FIELDS = "date,abstractNote,publicationTitle,DOI,url,extra,dateModified,language,shortTitle,accessDate";
const clone = <T>(v: T): T => (v === undefined ? v : (JSON.parse(JSON.stringify(v)) as T));
/** ISO "2026-01-02T03:04:05Z" -> Zotero's "2026-01-02 03:04:05" */
const toSqlDate = (s: unknown) => (typeof s === "string" ? s.replace("T", " ").replace(/Z$/, "") : "");
const stripHtml = (h: string) =>
	h
		.replace(/<\/(p|div|h\d|li|br)>|<br\s*\/?>/gi, "\n")
		.replace(/<[^>]+>/g, "")
		.replace(/&nbsp;/g, " ")
		.replace(/&lt;/g, "<")
		.replace(/&gt;/g, ">")
		.replace(/&quot;/g, '"')
		.replace(/&amp;/g, "&");

export function createModel(host: PluginHostServices, schema: SchemaApi, fire: Fire) {
	const req = host.request.bind(host);
	let nextItemId = 1;
	let nextColId = 1;
	const itemById = new Map<number, Item>();
	const itemByKey = new Map<string, Item>();
	const colById = new Map<number, Collection>();
	const colByKey = new Map<string, Collection>();
	const libraries = new Map<number, Library>();
	const notFound = (what: string) => new Error(`${what} not found`);

	// ---------------------------------------------------------------- Item

	class Item {
		_id: number | false = false;
		_data: Data;
		_libraryID = 1;
		_level: Level = "new";
		_children: ChildSummary[] | null = null;
		_row: ItemRow | null = null;
		_changed = new Map<string, unknown>();
		_relAdd = new Set<string>();
		_relDel = new Set<string>();
		_loading: Promise<void> | null = null;
		_erased = false;

		constructor(itemType?: string | number) {
			const t = itemType === undefined ? "" : typeof itemType === "number" ? schema.ItemTypes.getName(itemType) || "" : itemType;
			this._data = { key: "", itemType: t };
		}

		// -- identity
		get id(): number | false {
			return this._id;
		}
		get key(): string {
			return this._data.key;
		}
		set key(k: string) {
			if (this._level !== "new") throw new Error("Cannot change the key of a saved item");
			this._data.key = k; // Zinc generates its own key on save; the value is kept for the plugin until then
		}
		get libraryID(): number {
			return this._libraryID;
		}
		set libraryID(n: number) {
			if (this._level !== "new") throw new Error("Cannot change the library of a saved item");
			this._libraryID = n;
		}
		get itemType(): string {
			return this._data.itemType;
		}
		get itemTypeID(): number | false {
			return schema.ItemTypes.getID(this._data.itemType);
		}
		get parentKey(): string | false {
			return this._data.parentItem || false;
		}
		set parentKey(k: string | false) {
			this._setParent(k || null);
		}
		get parentID(): number | false {
			const k = this.parentKey;
			return k ? (itemByKey.get(k)?._id ?? false) : false;
		}
		set parentID(id: number | false) {
			const p = id ? itemById.get(id) : null;
			if (id && !p) throw notFound(`Parent item ${id}`);
			this._setParent(p ? p.key : null);
		}
		get parentItemID() {
			return this.parentID;
		}
		get parentItemKey() {
			return this.parentKey;
		}
		get version(): number {
			return Number(this._data.version ?? 0);
		}
		get dateAdded(): string {
			return toSqlDate(this._data.dateAdded);
		}
		get dateModified(): string {
			return toSqlDate(this._data.dateModified);
		}
		get deleted(): boolean {
			return !!this._data.deleted;
		}
		set deleted(v: boolean) {
			if (!!this._data.deleted === !!v) return;
			this._noteOld("deleted");
			if (v) this._data.deleted = 1;
			else delete this._data.deleted;
		}
		get synced() {
			return false;
		}
		get attachmentContentType(): string {
			return String(this._data.contentType ?? "");
		}
		get attachmentLinkMode(): string | undefined {
			return this._data.linkMode;
		}
		get isTopLevelItem() {
			return !this.parentKey;
		}

		_setParent(key: string | null) {
			if (this._level !== "new") throw new Error("Zinc cannot move an existing item to another parent");
			if (key) this._data.parentItem = key;
			else delete this._data.parentItem;
		}
		_noteOld(field: string) {
			if (!this._changed.has(field)) this._changed.set(field, field === "deleted" ? !!this._data.deleted : clone(this._data[field]));
		}
		/** a list that is not loaded must not be edited blindly: PATCH would replace the item's real list */
		_needs(prop: "tags" | "collections") {
			if (this._level === "row" && this._data[prop] === undefined)
				throw new Error(`Item ${this.key}: ${prop} not loaded; call await item.loadAllData() first`);
			this._data[prop] ??= [];
		}

		// -- type
		isRegularItem() {
			return !["note", "attachment", "annotation"].includes(this.itemType);
		}
		isNote() {
			return this.itemType === "note";
		}
		isAttachment() {
			return this.itemType === "attachment";
		}
		isAnnotation() {
			return this.itemType === "annotation";
		}
		isFeedItem() {
			return false;
		}
		isFileAttachment() {
			return this.isAttachment() && ["imported_file", "imported_url", "linked_file"].includes(String(this.attachmentLinkMode));
		}
		isImportedAttachment() {
			return this.isAttachment() && ["imported_file", "imported_url"].includes(String(this.attachmentLinkMode));
		}
		isPDFAttachment() {
			return this.isAttachment() && this.attachmentContentType === "application/pdf";
		}
		isEditable() {
			return libraries.get(this._libraryID)?.editable ?? true;
		}
		isTopLevel() {
			return this.isTopLevelItem;
		}
		isInTrash() {
			return this.deleted;
		}
		setType(type: string | number): boolean {
			const name = typeof type === "number" ? schema.ItemTypes.getName(type) : type;
			if (!name) throw new Error(`Invalid item type ${type}`);
			if (name === this._data.itemType) return false;
			this._noteOld("itemType");
			this._data.itemType = name;
			return true;
		}

		// -- fields
		getField(field: string | number, _unformatted?: boolean, _includeBaseMapped?: boolean): string {
			const f = typeof field === "number" ? String(schema.ItemFields.getName(field) || "") : field;
			const d = this._data;
			switch (f) {
				case "itemType":
					return d.itemType;
				case "key":
					return d.key;
				case "dateAdded":
					return this.dateAdded;
				case "dateModified":
					return this.dateModified;
				case "year": {
					const m = /\b(\d{4})\b/.exec(String(d.date ?? ""));
					return m ? m[1] : "";
				}
				case "firstCreator":
					return this._firstCreator();
				case "title":
					return d.itemType === "note" ? this.getNoteTitle() : String(d.title ?? "");
				case "parentItem":
					return d.parentItem ?? "";
			}
			const v = d[f];
			return v === undefined || v === null ? "" : String(v);
		}
		setField(field: string | number, value: unknown, _loadIn?: boolean): boolean {
			const f = typeof field === "number" ? String(schema.ItemFields.getName(field) || "") : field;
			if (!f || !schema.knownField(f)) throw new Error(`'${f}' is not a valid field`);
			if (["key", "itemType", "dateAdded", "version"].includes(f)) throw new Error(`Use the dedicated API to change '${f}'`);
			const v = value === null || value === undefined ? "" : typeof value === "string" ? value : String(value);
			if (this.getField(f) === v) return false;
			this._noteOld(f);
			this._data[f] = v;
			return true;
		}
		hasChanged() {
			return this._changed.size > 0 || this._relAdd.size > 0 || this._relDel.size > 0;
		}
		getChanges() {
			return Object.fromEntries(this._changed);
		}
		_firstCreator(): string {
			const primary = (this._data.creators ?? []).filter(
				(c) => !c.creatorType || ["author", "editor", "contributor"].includes(c.creatorType),
			);
			const authors = primary.filter((c) => !c.creatorType || c.creatorType === "author");
			const list = authors.length ? authors : primary;
			const nm = (c: Creator) => c.lastName ?? c.name ?? "";
			if (list.length === 0) return "";
			if (list.length === 1) return nm(list[0]);
			if (list.length === 2) return `${nm(list[0])} and ${nm(list[1])}`;
			return `${nm(list[0])} et al.`;
		}

		// -- creators
		_toZ(c: Creator): ZCreator {
			const single = c.lastName === undefined && c.name !== undefined;
			const t = c.creatorType || "author";
			return {
				firstName: single ? "" : (c.firstName ?? ""),
				lastName: single ? (c.name ?? "") : (c.lastName ?? ""),
				fieldMode: single ? 1 : 0,
				creatorTypeID: schema.CreatorTypes.getID(t),
				creatorType: t,
			};
		}
		_fromZ(z: Partial<ZCreator> & { name?: string }): Creator {
			const type =
				z.creatorType ||
				(typeof z.creatorTypeID === "number" ? schema.CreatorTypes.getName(z.creatorTypeID) || "" : "") ||
				"author";
			return z.fieldMode === 1
				? { creatorType: type, name: z.lastName ?? z.name ?? "" }
				: { creatorType: type, firstName: z.firstName ?? "", lastName: z.lastName ?? "" };
		}
		numCreators() {
			return (this._data.creators ?? []).length;
		}
		getCreators(): ZCreator[] {
			return (this._data.creators ?? []).map((c) => this._toZ(c));
		}
		getCreator(i: number): ZCreator | false {
			const c = this._data.creators?.[i];
			return c ? this._toZ(c) : false;
		}
		getCreatorsJSON(): Creator[] {
			return clone(this._data.creators ?? []);
		}
		setCreators(list: (Partial<ZCreator> & { name?: string })[]): boolean {
			const next = list.map((c) => this._fromZ(c));
			if (JSON.stringify(next) === JSON.stringify(this._data.creators ?? [])) return false;
			this._noteOld("creators");
			this._data.creators = next;
			return true;
		}
		setCreator(i: number, c: Partial<ZCreator> & { name?: string }): boolean {
			const all = this.getCreators();
			all[i] = { ...all[i], ...c } as ZCreator;
			return this.setCreators(all);
		}

		// -- tags
		getTags(): { tag: string; type: number }[] {
			return (this._data.tags ?? []).map((t) => ({ tag: t.tag, type: t.type ?? 0 }));
		}
		hasTag(name: string) {
			return (this._data.tags ?? []).some((t) => t.tag === name);
		}
		addTag(name: string, type = 0): boolean {
			name = String(name ?? "").trim();
			if (!name) return false;
			this._needs("tags");
			const cur = this._data.tags!;
			const hit = cur.find((t) => t.tag === name);
			if (hit && (hit.type ?? 0) === type) return false;
			this._noteOld("tags");
			if (hit) hit.type = type;
			else cur.push(type ? { tag: name, type } : { tag: name });
			return true;
		}
		removeTag(name: string): boolean {
			this._needs("tags");
			const cur = this._data.tags!;
			if (!cur.some((t) => t.tag === name)) return false;
			this._noteOld("tags");
			this._data.tags = cur.filter((t) => t.tag !== name);
			return true;
		}
		setTags(tags: (string | { tag: string; type?: number })[]): boolean {
			const next = tags
				.map((t) => (typeof t === "string" ? { tag: t } : { tag: t.tag, ...(t.type ? { type: t.type } : {}) }))
				.filter((t) => t.tag.trim());
			if (JSON.stringify(next) === JSON.stringify(this.getTags().map((t) => (t.type ? t : { tag: t.tag })))) return false;
			this._noteOld("tags");
			this._data.tags = next;
			return true;
		}
		removeAllTags(): boolean {
			return this.setTags([]);
		}

		// -- collections
		getCollections(): number[] {
			return (this._data.collections ?? []).map((k) => collectionFor(k)._id as number);
		}
		inCollection(c: number | string) {
			const key = typeof c === "number" ? colById.get(c)?.key : c;
			return !!key && (this._data.collections ?? []).includes(key);
		}
		addToCollection(c: number | string): boolean {
			const key = typeof c === "number" ? colById.get(c)?.key : c;
			if (!key) throw notFound(`Collection ${c}`);
			this._needs("collections");
			if (this._data.collections!.includes(key)) return false;
			this._noteOld("collections");
			this._data.collections!.push(key);
			return true;
		}
		removeFromCollection(c: number | string): boolean {
			const key = typeof c === "number" ? colById.get(c)?.key : c;
			if (!key) throw notFound(`Collection ${c}`);
			this._needs("collections");
			if (!this._data.collections!.includes(key)) return false;
			this._noteOld("collections");
			this._data.collections = this._data.collections!.filter((k) => k !== key);
			return true;
		}
		setCollections(ids: (number | string)[]): boolean {
			const keys = ids.map((c) => (typeof c === "number" ? colById.get(c)?.key : c)).filter((k): k is string => !!k);
			if (JSON.stringify([...keys].sort()) === JSON.stringify([...(this._data.collections ?? [])].sort())) return false;
			this._noteOld("collections");
			this._data.collections = keys;
			return true;
		}

		// -- relations
		getRelations(): Record<string, string | string[]> {
			return clone(this._data.relations ?? {});
		}
		getRelatedItems(): string[] {
			const r = this._data.relations?.["dc:relation"];
			return ([] as string[]).concat(r ?? []).map((u) => u.split("/").pop() ?? "");
		}
		addRelatedItem(item: Item): boolean {
			if (!item.key) throw new Error("related item must be saved");
			if (this.getRelatedItems().includes(item.key)) return false;
			this._relDel.delete(item.key);
			this._relAdd.add(item.key);
			return true;
		}
		removeRelatedItem(item: Item): boolean {
			if (!this.getRelatedItems().includes(item.key) && !this._relAdd.has(item.key)) return false;
			this._relAdd.delete(item.key);
			this._relDel.add(item.key);
			return true;
		}

		// -- children
		_kids(type: "attachment" | "note", includeTrashed?: boolean): number[] {
			return (this._children ?? [])
				.filter((c) => c.itemType === type)
				.map((c) => itemByKey.get(c.key))
				.filter((i): i is Item => !!i && (!!includeTrashed || !i.deleted))
				.map((i) => i._id as number);
		}
		/** needs loadAllData() first (rows carry only counts); returns [] until then */
		getAttachments(includeTrashed?: boolean): number[] {
			return this._kids("attachment", includeTrashed);
		}
		getNotes(includeTrashed?: boolean): number[] {
			return this._kids("note", includeTrashed);
		}
		numAttachments() {
			return this._children
				? this._children.filter((c) => c.itemType === "attachment").length
				: Number(this._row?.attachmentCount ?? 0);
		}
		numNotes() {
			return this._children ? this._children.filter((c) => c.itemType === "note").length : Number(this._row?.noteCount ?? 0);
		}
		/** the PDF (else first file) attachment; false when none */
		async getBestAttachment(): Promise<Item | false> {
			await this.loadAllData();
			const att = (this._children ?? []).filter((c) => c.itemType === "attachment");
			const pick = att.find((c) => c.contentType === "application/pdf" && c.hasFile) ?? att.find((c) => c.hasFile) ?? att[0];
			return (pick && itemByKey.get(pick.key)) || false;
		}
		async getBestAttachments(): Promise<Item[]> {
			const b = await this.getBestAttachment();
			return b ? [b] : [];
		}
		/** Zinc's API does not expose attachment paths: always false (use /attachments/:key/file for bytes) */
		async getFilePathAsync(): Promise<string | false> {
			return false;
		}
		getAnnotations(): Item[] {
			return [];
		}

		// -- notes
		getNote(): string {
			return String(this._data.note ?? "");
		}
		setNote(html: string): boolean {
			if (this.itemType !== "note") throw new Error("setNote() can only be called on notes");
			return this.setField("note", html);
		}
		getNoteTitle(): string {
			if (this.itemType !== "note") return "";
			const line = stripHtml(this.getNote())
				.split("\n")
				.find((l) => l.trim());
			return (line ?? String(this._data.title ?? "")).trim().slice(0, 120);
		}
		getDisplayTitle(_includeAuthorAndDate?: boolean): string {
			return this.itemType === "note" ? this.getNoteTitle() : String(this._data.title ?? "");
		}

		// -- loading
		/** fetch the full item (fields, children, tags, collections); resolves at once when already full */
		async loadAllData(reload = false): Promise<void> {
			if (this._level === "new" || (this._level === "full" && !reload)) return;
			this._loading ??= (async () => {
				try {
					adoptDetail(await req<ItemDetail>("GET", `/items/${this.key}`), this._libraryID);
				} finally {
					this._loading = null;
				}
			})();
			return this._loading;
		}
		async loadDataType() {
			return this.loadAllData();
		}
		isAllDataTypesLoaded() {
			return this._level !== "row";
		}

		// -- saving
		save = (opts?: SaveOptions) => this.saveTx(opts);
		async saveTx(opts: SaveOptions = {}): Promise<number | false> {
			if (this._erased) throw new Error("Item has been erased");
			if (!this.itemType) throw new Error("Item type must be set before saving");
			if (this._level === "new") return this._create(opts);
			if (!this.hasChanged()) return false;
			const changed = Object.fromEntries(this._changed);
			const patch: Record<string, unknown> = {};
			for (const f of this._changed.keys()) patch[f] = f === "deleted" ? (this._data.deleted ? 1 : 0) : this._data[f];
			const hadRelations = this._relAdd.size > 0 || this._relDel.size > 0;
			if (Object.keys(patch).length) {
				const detail = await req<ItemDetail>("PATCH", `/items/${this.key}`, { data: patch });
				this._changed.clear();
				adoptDetail(detail, this._libraryID);
			}
			if (this._relAdd.size) await req("POST", `/items/${this.key}/related`, { keys: [...this._relAdd] });
			if (this._relDel.size) await req("DELETE", `/items/${this.key}/related`, { keys: [...this._relDel] });
			this._relAdd.clear();
			this._relDel.clear();
			if (hadRelations) await this.loadAllData(true);
			if (!opts.skipNotifier) {
				const id = this._id as number;
				fire("deleted" in patch && patch.deleted ? "trash" : "modify", "item", [id], { [id]: { changed } });
				if ("collections" in changed) fire("modify", "collection-item", [id]);
			}
			return this._id as number;
		}
		async _create(opts: SaveOptions): Promise<number> {
			const { key: _k, dateAdded: _a, dateModified: _m, version: _v, ...data } = clone(this._data) as Data;
			const body: Record<string, unknown> = { data };
			if (this._libraryID !== 1) body.library = this._libraryID;
			const detail = await req<ItemDetail>("POST", "/items", body);
			this._changed.clear();
			this._data.key = detail.data.key;
			register(this, detail.data.key);
			this._level = "row"; // adoptDetail upgrades it to "full"
			adoptDetail(detail, this._libraryID);
			if (!opts.skipNotifier) {
				fire("add", "item", [this._id as number]);
				for (const ck of detail.collections) fire("add", "collection-item", [`${collectionFor(ck)._id}-${this._id}`]);
			}
			return this._id as number;
		}
		async eraseTx(opts: SaveOptions = {}): Promise<void> {
			if (this._level === "new") return;
			// the core has no permanent delete route: the item goes to the trash (restorable), and plugins see it as erased
			await req("PATCH", `/items/${this.key}`, { data: { deleted: 1 } });
			const id = this._id as number;
			const extra = {
				[id]: { libraryID: this._libraryID, key: this.key, itemType: this.itemType, parentKey: this._data.parentItem },
			};
			this._erased = true;
			itemById.delete(id);
			itemByKey.delete(this.key);
			if (!opts.skipNotifier) fire("delete", "item", [id], extra);
		}
		erase = (opts?: SaveOptions) => this.eraseTx(opts);

		toJSON(_options?: unknown): Record<string, unknown> {
			const d = clone(this._data);
			d.tags ??= [];
			d.collections ??= [];
			d.relations ??= {};
			return { version: this.version, ...d };
		}
		toResponseJSON(options?: unknown) {
			return { key: this.key, version: this.version, library: { id: this._libraryID }, data: this.toJSON(options) };
		}
		getURI() {
			return `http://zotero.org/users/local/${this.key}/items/${this.key}`;
		}
	}

	// ---------------------------------------------------------------- cache plumbing

	function register(item: Item, key: string) {
		if (item._id === false) item._id = nextItemId++;
		itemById.set(item._id, item);
		itemByKey.set(key, item);
	}
	const rank = (l: Level) => (l === "full" ? 2 : l === "row" ? 1 : 0);
	/** get-or-create the cached object for a key; merge `data` unless it would downgrade a fully loaded item */
	function upsert(data: Data, libraryID: number, level: Level): Item {
		let it = itemByKey.get(data.key);
		if (!it) {
			it = new Item(data.itemType);
			it._level = level;
			it._libraryID = libraryID;
			it._data = clone(data);
			register(it, data.key);
			return it;
		}
		if (it._changed.size) return it; // unsaved edits win over a refresh
		if (rank(level) >= rank(it._level)) {
			it._data = clone(data);
			it._level = level;
		} else if (data.title !== undefined) {
			it._data.title = data.title; // a row never overwrites a full item, but it can refresh the title
		}
		if (libraryID) it._libraryID = libraryID;
		return it;
	}
	function adoptRow(row: ItemRow, libraryID = 1): Item {
		const fields = (row.fields ?? {}) as Record<string, string | null>;
		const data: Data = { key: row.key, itemType: row.itemType, title: row.title };
		for (const [k, v] of Object.entries(fields)) if (v !== null && v !== undefined) data[k] = v;
		if (row.dateAdded) data.dateAdded = row.dateAdded;
		if (row.publication && data.publicationTitle === undefined) data.publicationTitle = row.publication;
		if (row.year !== undefined && row.year !== null && data.date === undefined) data.date = String(row.year);
		if (row.creators)
			data.creators = row.creators.map((c) => ({
				creatorType: c.creatorType || "author",
				...(c.name !== undefined && c.lastName === undefined
					? { name: c.name }
					: { firstName: c.firstName ?? "", lastName: c.lastName ?? "" }),
			}));
		if (row.tags) data.tags = row.tags.map((t) => ({ tag: t.tag, ...(t.type ? { type: t.type } : {}) }));
		const it = upsert(data, libraryID, "row");
		it._row = row;
		return it;
	}
	function adoptChild(c: ChildSummary, parent: Item): Item {
		const data: Data = { key: c.key, itemType: c.itemType, title: c.title, parentItem: parent.key };
		if (c.contentType) data.contentType = c.contentType;
		if (c.linkMode) data.linkMode = c.linkMode;
		return upsert(data, parent._libraryID, "row");
	}
	function adoptDetail(detail: ItemDetail, libraryID = 1): Item {
		const data: Data = {
			...detail.data,
			tags: detail.tags.map((t) => ({ tag: t.tag, ...(t.type ? { type: t.type } : {}) })),
			collections: detail.collections,
		};
		const it = upsert(data, libraryID, "full");
		it._children = detail.children;
		for (const c of detail.children) adoptChild(c, it);
		for (const ck of detail.collections) collectionFor(ck, libraryID);
		return it;
	}

	// ---------------------------------------------------------------- Collection

	interface ColData {
		key: string;
		name: string;
		parentKey: string | null;
		libraryID: number;
	}
	class Collection {
		_id: number | false = false;
		_data: ColData = { key: "", name: "", parentKey: null, libraryID: 1 };
		_changed = new Set<string>();
		_add = new Set<string>();
		_del = new Set<string>();
		_isNew = true;
		_erased = false;
		constructor(init?: { name?: string; libraryID?: number; parentID?: number; parentKey?: string }) {
			if (init?.name) this._data.name = init.name;
			if (init?.libraryID) this._data.libraryID = init.libraryID;
			if (init?.parentKey) this._data.parentKey = init.parentKey;
			if (init?.parentID) this.parentID = init.parentID;
		}
		get id() {
			return this._id;
		}
		get key() {
			return this._data.key;
		}
		get name() {
			return this._data.name;
		}
		set name(v: string) {
			this.setName(v);
		}
		setName(v: string) {
			if (v === this._data.name) return;
			this._data.name = v;
			this._changed.add("name");
		}
		get libraryID() {
			return this._data.libraryID;
		}
		set libraryID(n: number) {
			if (!this._isNew) throw new Error("Cannot change the library of a saved collection");
			this._data.libraryID = n;
		}
		get parentKey(): string | false {
			return this._data.parentKey ?? false;
		}
		set parentKey(k: string | false) {
			if ((this._data.parentKey ?? false) === k) return;
			this._data.parentKey = k || null;
			this._changed.add("parentKey");
		}
		get parentID(): number | false {
			const k = this._data.parentKey;
			return k ? (colByKey.get(k)?._id ?? false) : false;
		}
		set parentID(id: number | false) {
			const p = id ? colById.get(id) : null;
			if (id && !p) throw notFound(`Collection ${id}`);
			this.parentKey = p ? p.key : false;
		}
		get parent(): Collection | null | undefined {
			return this.parentID ? colById.get(this.parentID as number) : null;
		}
		get deleted() {
			return false;
		}
		get version() {
			return 0;
		}
		getChildCollections(asIDs = false) {
			const kids = [...colById.values()].filter((c) => c._data.parentKey === this.key && !c._erased);
			return asIDs ? kids.map((c) => c._id) : kids;
		}
		hasChildCollections() {
			return this.getChildCollections().length > 0;
		}
		/** top-level items directly in the collection (the core lists no children here); loads them into the cache */
		async getChildItems(asIDs = false, includeTrashed = false): Promise<(Item | number)[]> {
			const rows = await listAll({ collection: this.key, library: this.libraryID });
			let items = rows.map((r) => adoptRow(r, this.libraryID));
			if (includeTrashed) {
				const trashed = await listAll({ collection: this.key, library: this.libraryID, trash: true });
				items = items.concat(trashed.map((r) => adoptRow(r, this.libraryID)));
			}
			return asIDs ? items.map((i) => i._id as number) : items;
		}
		hasItem(item: Item | number): boolean {
			const it = typeof item === "number" ? itemById.get(item) : item;
			return !!it && (it._data.collections ?? []).includes(this.key);
		}
		addItem(id: number) {
			const it = itemById.get(id);
			if (!it) throw notFound(`Item ${id}`);
			this._del.delete(it.key);
			this._add.add(it.key);
		}
		addItems(ids: number[]) {
			ids.forEach((i) => this.addItem(i));
		}
		removeItem(id: number) {
			const it = itemById.get(id);
			if (!it) throw notFound(`Item ${id}`);
			this._add.delete(it.key);
			this._del.add(it.key);
		}
		removeItems(ids: number[]) {
			ids.forEach((i) => this.removeItem(i));
		}
		save = (opts?: SaveOptions) => this.saveTx(opts);
		async saveTx(opts: SaveOptions = {}): Promise<number | false> {
			if (this._erased) throw new Error("Collection has been erased");
			if (!this._data.name.trim()) throw new Error("Collection name must be set");
			let event: "add" | "modify" | null = null;
			if (this._isNew) {
				const c = await req<{ key: string }>("POST", "/collections", {
					name: this._data.name,
					parentKey: this._data.parentKey ?? undefined,
					...(this._data.libraryID !== 1 ? { library: this._data.libraryID } : {}),
				});
				this._data.key = c.key;
				this._isNew = false;
				if (this._id === false) this._id = nextColId++;
				colById.set(this._id, this);
				colByKey.set(c.key, this);
				event = "add";
			} else if (this._changed.size) {
				await req("PATCH", `/collections/${this.key}`, { name: this._data.name, parentKey: this._data.parentKey });
				event = "modify";
			}
			this._changed.clear();
			const pairs = (keys: Iterable<string>) =>
				[...keys]
					.map((k) => itemByKey.get(k)?._id)
					.filter((x): x is number => typeof x === "number")
					.map((i) => `${this._id}-${i}`);
			if (this._add.size) {
				await req("POST", `/collections/${this.key}/items`, { keys: [...this._add] });
				for (const k of this._add) {
					const it = itemByKey.get(k);
					if (it && !it._data.collections?.includes(this.key)) (it._data.collections ??= []).push(this.key);
				}
				if (!opts.skipNotifier) fire("add", "collection-item", pairs(this._add));
				event ??= "modify";
			}
			if (this._del.size) {
				await req("DELETE", `/collections/${this.key}/items`, { keys: [...this._del] });
				for (const k of this._del) {
					const it = itemByKey.get(k);
					if (it?._data.collections) it._data.collections = it._data.collections.filter((c) => c !== this.key);
				}
				if (!opts.skipNotifier) fire("remove", "collection-item", pairs(this._del));
				event ??= "modify";
			}
			this._add.clear();
			this._del.clear();
			if (event && !opts.skipNotifier) fire(event, "collection", [this._id as number]);
			return event ? (this._id as number) : false;
		}
		async eraseTx(opts: SaveOptions = {}): Promise<void> {
			if (this._isNew) return;
			await req("DELETE", `/collections/${this.key}`); // items are kept, as in Zotero without deleteItems
			const id = this._id as number;
			const extra = { [id]: { libraryID: this.libraryID, key: this.key } };
			this._erased = true;
			colById.delete(id);
			colByKey.delete(this.key);
			if (!opts.skipNotifier) fire("delete", "collection", [id], extra);
		}
		erase = (opts?: SaveOptions) => this.eraseTx(opts);
	}

	function collectionFor(key: string, libraryID = 1): Collection {
		let c = colByKey.get(key);
		if (!c) {
			c = new Collection();
			c._data.key = key;
			c._data.libraryID = libraryID;
			c._isNew = false;
			c._id = nextColId++;
			colById.set(c._id, c);
			colByKey.set(key, c);
		}
		return c;
	}
	interface CollectionDto {
		key: string;
		name: string;
		parentKey: string | null;
	}
	async function loadCollections(libraryID: number): Promise<Collection[]> {
		const list = await req<CollectionDto[]>("GET", "/collections" + (libraryID > 1 ? `?library=${libraryID}` : ""));
		const seen = new Set<string>();
		const out = list.map((d) => {
			const c = collectionFor(d.key, libraryID);
			if (!c._changed.size) {
				c._data.name = d.name;
				c._data.parentKey = d.parentKey;
			}
			c._data.libraryID = libraryID;
			seen.add(d.key);
			return c;
		});
		// collections removed elsewhere drop out of the cache
		for (const [k, c] of colByKey)
			if (c.libraryID === libraryID && !seen.has(k) && !c._isNew) {
				colByKey.delete(k);
				colById.delete(c._id as number);
			}
		return out;
	}

	// ---------------------------------------------------------------- listing

	interface ListQ {
		library?: number;
		collection?: string;
		tag?: string;
		q?: string;
		qmode?: string;
		trash?: boolean;
		unfiled?: boolean;
	}
	/** every top-level row of a listing, paged; rows carry the common fields, creators and tags */
	async function listAll(q: ListQ, cap = Infinity): Promise<ItemRow[]> {
		const out: ItemRow[] = [];
		for (let offset = 0; out.length < cap; offset += PAGE) {
			const p = new URLSearchParams({
				sort: "dateAdded",
				dir: "asc",
				limit: String(PAGE),
				offset: String(offset),
				fields: ROW_FIELDS,
				include: "creators,tags",
			});
			if (q.library && q.library > 1) p.set("library", String(q.library));
			if (q.collection) p.set("collection", q.collection);
			if (q.tag) p.set("tag", q.tag);
			if (q.q) p.set("q", q.q);
			if (q.qmode) p.set("qmode", q.qmode);
			if (q.trash) p.set("trash", "1");
			if (q.unfiled) p.set("unfiled", "1");
			const page = await req<{ total: number; items: ItemRow[] }>("GET", "/items?" + p);
			out.push(...page.items);
			if (page.items.length < PAGE || out.length >= page.total) break;
		}
		return out.slice(0, cap);
	}

	/** run `fn` over `list` with at most `n` in flight */
	async function pool<T, R>(list: T[], n: number, fn: (x: T) => Promise<R>): Promise<R[]> {
		const out: R[] = new Array(list.length);
		let i = 0;
		await Promise.all(
			Array.from({ length: Math.min(n, list.length) }, async () => {
				while (i < list.length) {
					const at = i++;
					out[at] = await fn(list[at]);
				}
			}),
		);
		return out;
	}

	// ---------------------------------------------------------------- Zotero.Items

	const asItem = (v: unknown): Item | false =>
		typeof v === "number" ? (itemById.get(v) ?? false) : typeof v === "string" ? (itemByKey.get(v) ?? false) : false;
	const Items = {
		/** sync, cache only: id (or Zinc key) -> item, false when not loaded; an array gives an array of the found ones */
		get(ids: number | string | (number | string)[]): Item | false | Item[] {
			return Array.isArray(ids) ? (ids.map(asItem).filter(Boolean) as Item[]) : asItem(ids);
		},
		/** like get, but loads full data (fields, children, tags, collections) for items that only came from a list row */
		async getAsync(ids: number | string | (number | string)[]): Promise<Item | false | Item[]> {
			const list = (Array.isArray(ids) ? ids : [ids]).map((x) => ({ x, it: asItem(x) }));
			// an unknown Zinc key is fetched; an unknown numeric id cannot be (ids are minted here)
			await pool(list, 8, async (e) => {
				if (e.it) await e.it.loadAllData();
				else if (typeof e.x === "string") e.it = await Items.getByLibraryAndKeyAsync(1, e.x);
			});
			return Array.isArray(ids) ? (list.map((e) => e.it).filter(Boolean) as Item[]) : list[0].it || false;
		},
		getByLibraryAndKey(libraryID: number, key: string): Item | false {
			const it = itemByKey.get(key);
			return it && it._libraryID === libraryID ? it : false;
		},
		async getByLibraryAndKeyAsync(libraryID: number, key: string): Promise<Item | false> {
			let it = itemByKey.get(key);
			if (!it) {
				try {
					it = adoptDetail(await req<ItemDetail>("GET", `/items/${key}`), libraryID);
				} catch (e) {
					if ((e as { status?: number }).status === 404) return false;
					throw e;
				}
			} else await it.loadAllData();
			return it._libraryID === libraryID ? it : false;
		},
		getIDFromLibraryAndKey: (libraryID: number, key: string) => {
			const it = Items.getByLibraryAndKey(libraryID, key);
			return it ? it._id : false;
		},
		/** top-level items of a library; with onlyTop=false also their children (one detail request per parent that has any) */
		async getAll(libraryID = 1, onlyTop = false, includeDeleted = false): Promise<Item[]> {
			const rows = await listAll({ library: libraryID });
			let items = rows.map((r) => adoptRow(r, libraryID));
			if (includeDeleted)
				items = items.concat((await listAll({ library: libraryID, trash: true })).map((r) => adoptRow(r, libraryID)));
			if (!onlyTop) {
				const parents = items.filter((i) => i.numAttachments() + i.numNotes() > 0);
				await pool(parents, 8, (p) => p.loadAllData());
				for (const p of parents) for (const c of p._children ?? []) items.push(itemByKey.get(c.key)!);
			}
			return items;
		},
		/** the top-level ancestor of each item, de-duplicated (sync: needs the parents cached) */
		getTopLevel(items: Item[]): Item[] {
			const out = new Set<Item>();
			for (const it of items) {
				let cur: Item = it;
				for (let n = 0; n < 5 && cur._data.parentItem; n++) {
					const p = itemByKey.get(cur._data.parentItem);
					if (!p) break;
					cur = p;
				}
				out.add(cur);
			}
			return [...out];
		},
		async loadDataTypes(items: Item[]): Promise<void> {
			await pool(items, 8, (i) => i.loadAllData());
		},
		/** moves to the trash (the core has no permanent delete); fires "delete" */
		async erase(ids: number | number[], opts?: SaveOptions): Promise<void> {
			for (const id of ([] as number[]).concat(ids)) {
				const it = itemById.get(id);
				if (it) await it.eraseTx(opts);
			}
		},
		async trash(ids: number | number[]): Promise<void> {
			for (const id of ([] as number[]).concat(ids)) {
				const it = itemById.get(id);
				if (!it) continue;
				it.deleted = true;
				await it.saveTx();
			}
		},
		emptyTrash: () => Promise.reject(new Error("Zotero.Items.emptyTrash is not supported")),
	};

	// ---------------------------------------------------------------- Zotero.Collections

	const Collections = {
		get(ids: number | number[]): Collection | false | Collection[] {
			return Array.isArray(ids) ? (ids.map((i) => colById.get(i)).filter(Boolean) as Collection[]) : (colById.get(ids) ?? false);
		},
		async getAsync(ids: number | number[]) {
			return Collections.get(ids);
		},
		getByLibrary(libraryID: number, asIDs = false) {
			const list = [...colById.values()].filter((c) => c.libraryID === libraryID);
			return asIDs ? list.map((c) => c._id) : list;
		},
		getByParent(parentID: number, asIDs = false) {
			const p = colById.get(parentID);
			const list = p ? (p.getChildCollections() as Collection[]) : [];
			return asIDs ? list.map((c) => c._id) : list;
		},
		getByLibraryAndKey(libraryID: number, key: string): Collection | false {
			const c = colByKey.get(key);
			return c && c.libraryID === libraryID ? c : false;
		},
		async getByLibraryAndKeyAsync(libraryID: number, key: string) {
			return Collections.getByLibraryAndKey(libraryID, key);
		},
		getIDFromLibraryAndKey(libraryID: number, key: string) {
			const c = Collections.getByLibraryAndKey(libraryID, key);
			return c ? c._id : false;
		},
		async erase(ids: number | number[]) {
			for (const id of ([] as number[]).concat(ids)) await colById.get(id)?.eraseTx();
		},
	};

	// ---------------------------------------------------------------- Zotero.Search (subset)

	type Cond = { condition: string; operator: string; value: unknown; required: boolean };
	const TEXT_FIELDS = ["title", "creator", "date", "publicationTitle", "abstractNote", "DOI", "url", "extra", "field", "anyField"];
	class Search {
		libraryID = 1;
		_conds: Cond[] = [];
		addCondition(condition: string, operator: string, value: unknown = "", required = true): number {
			this._conds.push({ condition, operator, value, required });
			return this._conds.length - 1;
		}
		clearConditions() {
			this._conds = [];
		}
		getConditions() {
			return Object.fromEntries(this._conds.map((c, i) => [i, { id: i, ...c }]));
		}
		/** ids of the matching top-level items (loaded into the cache). Supported: quicksearch-*, one text condition ("contains" on
		 *  title/creator/date/..., which searches the quick-search fields), tag/collection/itemType/key "is", deleted, noChildren, libraryID. */
		async search(): Promise<number[]> {
			const q: ListQ = { library: this.libraryID };
			const tags: string[] = [];
			const types: string[] = [];
			const keys: string[] = [];
			const text = (v: string, mode: string) => {
				if (q.q) throw new Error("Zotero.Search: only one text condition is supported");
				q.q = v;
				q.qmode = mode;
			};
			for (const c of this._conds) {
				const v = String(c.value);
				const needIs = () => {
					if (c.operator !== "is") throw new Error(`Zotero.Search: '${c.condition}' supports only the 'is' operator`);
				};
				if (c.condition.startsWith("quicksearch-")) text(v, c.condition.slice("quicksearch-".length));
				else if (TEXT_FIELDS.includes(c.condition)) {
					if (c.operator !== "contains")
						throw new Error(`Zotero.Search: operator '${c.operator}' on '${c.condition}' is not supported`);
					text(v, c.condition === "title" || c.condition === "creator" ? "titleCreatorYear" : "fields");
				} else if (c.condition === "tag") (needIs(), tags.push(v));
				else if (c.condition === "collection") (needIs(), (q.collection = colById.get(Number(v))?.key ?? v));
				else if (c.condition === "itemType") (needIs(), types.push(v));
				else if (c.condition === "key") keys.push(v);
				else if (c.condition === "deleted") q.trash = v === "true" || v === "1";
				else if (c.condition === "libraryID") q.library = Number(v);
				else if (c.condition === "noChildren" || c.condition === "includeParentsAndChildren")
					continue; // lists are top-level already
				else throw new Error(`Zotero.Search: condition '${c.condition}' is not supported`);
			}
			if (tags.length) q.tag = tags[0];
			let rows = await listAll(q);
			if (tags.length > 1) rows = rows.filter((r) => tags.every((t) => r.tags?.some((x) => x.tag === t)));
			if (types.length) rows = rows.filter((r) => types.includes(r.itemType));
			if (keys.length) rows = rows.filter((r) => keys.includes(r.key));
			return rows.map((r) => adoptRow(r, q.library ?? 1)._id as number);
		}
		async searchAsync() {
			return this.search();
		}
	}

	// ---------------------------------------------------------------- hooks for the host (zoteroInternals) and the global

	return {
		Item,
		Items,
		Collection,
		Collections,
		Search,
		itemFromRow: (row: ItemRow, libraryID = 1) => adoptRow(row, libraryID),
		itemFromData: (data: Data, libraryID = 1) => upsert(data, libraryID, "full"),
		itemByKey: (key: string) => itemByKey.get(key) ?? null,
		/** load (or refresh) the top-level items of a library into the cache; `cap` bounds the work */
		async preload(libraryID = 1, cap = 5000): Promise<number> {
			return (await listAll({ library: libraryID }, cap)).map((r) => adoptRow(r, libraryID)).length;
		},
		loadCollections,
		setLibraries(list: Library[]) {
			libraries.clear();
			for (const l of list) libraries.set(l.id, l);
		},
		libraries: () => [...libraries.values()],
	};
}
export type Model = ReturnType<typeof createModel>;
