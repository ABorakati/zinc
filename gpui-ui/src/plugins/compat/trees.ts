// Stand-ins for Zotero's collection tree and item tree (chrome://zotero/content/collectionTree.js, itemTree.js, collectionViewItemTree.js),
// the pickers plugins embed in their own dialogs (better-notes' note picker: `CollectionTree.init(el, opts)` + `ItemTree.init(el, opts)`).
// They draw with the VirtualizedTable stand-in over Zinc's real data (Zotero.Libraries / Collections / Items of the plugin layer) and keep the
// view API plugins drive: selection, getRow(i), rowCount, makeVisible, changeCollectionTreeRow(s), getSelectedItems, setFilter, ...
//
// Differences from Zotero: the collection tree has library and collection rows only (no Unfiled / Duplicates / Trash / Feeds / Retracted
// rows; `hideSources` is accepted); the item tree shows the top-level items of the selected rows, sorted by title, with child notes and
// attachments under an expandable parent (loaded when it is opened); the columns are fixed (Title, Creator, Year) and cannot be sorted,
// resized or picked; no drag and drop, context menus or inline editing; `setFilter("search", text)` matches the cached title, creators,
// year, note text and tags (not the core's full-text search).
import type { PluginElement, PluginHostServices } from "../contract";
import { createElement } from "./react";
import { render as renderInto, unmountComponentAtNode } from "./react-dom";
import { renderCell, TreeSelection, VirtualizedTable } from "./virtualized-table";

type Any = any;
type El = PluginElement;

/** the table draws every row it is given (no windowing): a long list shows its first rows and says so */
const MAX_ROWS = 1000;

export interface TreeContext {
	/** the Zotero object plugins see (read when a tree is created, not when the module is required) */
	zotero(): Any;
	host: PluginHostServices;
}

const mk = (container: El, tag: string, cls?: string): El => {
	const e = (container.ownerDocument as Any).createElement(tag);
	if (cls) e.className = cls;
	return e;
};

/** Mount a VirtualizedTable in `container`; returns the instance (react-dom's ref). */
function mountTable(container: El, props: Record<string, unknown>): VirtualizedTable {
	let inst: VirtualizedTable | null = null;
	renderInto(createElement(VirtualizedTable as Any, { ...props, ref: (r: unknown) => (inst = r as VirtualizedTable) }), container);
	return inst as unknown as VirtualizedTable;
}

/** The first cell of a tree row: indent, an open / closed marker for containers, then the text. */
function treeCell(index: number, text: string, column: Any, level: number, state: "open" | "closed" | null, toggle: () => void): El {
	const cell = renderCell(index, "", column);
	const doc = cell.ownerDocument as Any;
	Object.assign(cell.style as Any, { display: "flex", flexDirection: "row", alignItems: "center", paddingLeft: `${4 + level * 14}px` });
	const tw = doc.createElement("span");
	tw.className = "twisty";
	Object.assign(tw.style as Any, { flex: "0 0 12px", width: "12px" });
	tw.textContent = state === "open" ? "▾" : state === "closed" ? "▸" : "";
	if (state)
		tw.addEventListener("click", (e: Any) => {
			e.stopPropagation?.();
			toggle();
		});
	const label = doc.createElement("span");
	label.className = "label";
	Object.assign(label.style as Any, {
		flex: "1 1 0px",
		minWidth: "0",
		overflow: "hidden",
		whiteSpace: "nowrap",
		textOverflow: "ellipsis",
	});
	label.textContent = text;
	cell.appendChild(tw);
	cell.appendChild(label);
	return cell;
}

// ------------------------------------------------------------------------------------------------ collection tree

class Listeners {
	private fns = new Set<(...a: unknown[]) => unknown>();
	addListener = (fn: (...a: unknown[]) => unknown) => void this.fns.add(fn);
	removeListener = (fn: (...a: unknown[]) => unknown) => void this.fns.delete(fn);
	run(...args: unknown[]) {
		for (const f of [...this.fns]) {
			try {
				f(...args);
			} catch (e) {
				console.error("[plugin tree] listener threw:", e);
			}
		}
	}
}

/** The CollectionTreeRow of Zotero (library or collection), with the predicates plugins test. */
export class CollectionTreeRow {
	_search = "";
	constructor(
		public view: CollectionTreeView,
		public type: "library" | "collection",
		public ref: Any,
		public level: number,
		public libraryID: number,
	) {}
	get id(): string {
		return this.type === "library" ? `L${this.libraryID}` : `C${this.ref.id}`;
	}
	get editable(): boolean {
		return this.ref?.editable ?? true;
	}
	get filesEditable(): boolean {
		return this.editable;
	}
	get visibilityGroup(): string {
		return "default";
	}
	get isOpen(): boolean {
		return this.view._open.has(this.id);
	}
	get name(): string {
		return this.ref?.name ?? "";
	}
	isLibrary = (_includeGlobal?: boolean) => this.type === "library";
	isCollection = () => this.type === "collection";
	isSearch = () => false;
	isGroup = () => this.type === "library" && this.libraryID !== 1;
	isTrash = () => false;
	isFeed = () => false;
	isFeeds = () => false;
	isDuplicates = () => false;
	isUnfiled = () => false;
	isRetracted = () => false;
	isPublications = () => false;
	isShare = () => false;
	isBucket = () => false;
	isHeader = () => false;
	isSearchMode = () => false;
	isContainer(): boolean {
		return this.type === "library" ? this.view._collectionsOf(this.libraryID).length > 0 : this.ref.hasChildCollections();
	}
	getName = () => this.name;
	setSearch(text: string) {
		this._search = text ?? "";
	}
	getSearchText = () => this._search;
	/** the top-level items shown for this row (loaded through the plugin layer) */
	async getItems(): Promise<Any[]> {
		const Z = this.view.ctx.zotero();
		if (this.type === "collection") return (await this.ref.getChildItems()) as Any[];
		return (await Z.Items.getAll(this.libraryID, true)) as Any[];
	}
}

export class CollectionTreeView {
	/** ids ("L1", "C7") of the open rows; libraries start open */
	_open = new Set<string>();
	rows: CollectionTreeRow[] = [];
	hideSources: string[] = [];
	onSelect = new Listeners();
	table!: VirtualizedTable;
	private observer: string | null = null;
	private dead = false;
	private pending = false;

	constructor(
		public ctx: TreeContext,
		private container: El,
		private opts: Any,
	) {
		this.build();
		this.table = mountTable(container, {
			id: opts.id ?? "collection-tree",
			getRowCount: () => this.rows.length,
			multiSelect: opts.multiSelect !== false,
			staticColumns: true,
			showHeader: false,
			columns: [{ dataKey: "name", label: "Collections", primary: true, flex: 1 }],
			renderItem: (i: number, sel: TreeSelection, old: El | undefined, cols: Any[]) => this.renderRow(i, sel, old, cols),
			onSelectionChange: (sel: TreeSelection, debounce?: boolean) => this.opts.onSelectionChange?.(sel, debounce),
			onActivate: (_e: unknown, indices: number[]) => {
				const r = this.rows[indices[0]];
				if (r?.isContainer()) this.toggleOpenState(indices[0]);
			},
			getRowString: (i: number) => this.rows[i]?.name ?? "",
		});
		const Z = ctx.zotero();
		try {
			this.observer = Z.Notifier.registerObserver(
				{
					notify: () => {
						if (this.pending || this.dead) return;
						this.pending = true;
						queueMicrotask(() => {
							this.pending = false;
							if (!this.dead) this.refresh();
						});
					},
				},
				["collection", "library"],
				"collectionTree",
			);
		} catch {
			/* no Notifier: the tree just does not follow changes */
		}
	}

	get selection(): TreeSelection {
		return this.table.selection;
	}
	get rowCount(): number {
		return this.rows.length;
	}
	get focused(): boolean {
		return true;
	}
	get selectedTreeRow(): CollectionTreeRow | null {
		const i = this.selection.focused;
		return this.selection.count ? (this.rows[i] ?? this.rows[[...this.selection.selected][0]] ?? null) : null;
	}
	getRow(index: number): CollectionTreeRow {
		return this.rows[index];
	}
	runListeners(name: string) {
		if (name === "select") this.onSelect.run();
	}
	isContainer = (i: number) => !!this.rows[i]?.isContainer();
	isContainerOpen = (i: number) => !!this.rows[i]?.isOpen;
	isContainerEmpty = (i: number) => !this.rows[i]?.isContainer();
	getLevel = (i: number) => this.rows[i]?.level ?? 0;
	getParentIndex(i: number): number {
		const lvl = this.rows[i]?.level ?? 0;
		for (let j = i - 1; j >= 0; j--) if (this.rows[j].level < lvl) return j;
		return -1;
	}
	getSelectedCollection(asID = false): Any {
		const r = this.selectedTreeRow;
		return r && r.type === "collection" ? (asID ? r.ref.id : r.ref) : false;
	}
	getSelectedLibraryID(): number | false {
		return this.selectedTreeRow?.libraryID ?? false;
	}
	getRowIndexByID(id: string): number {
		return this.rows.findIndex((r) => r.id === id);
	}
	async waitForLoad() {}
	/** Zotero shows the tree once its data is in; here: restore the last viewed folder, else the first library, when nothing is selected. */
	async makeVisible() {
		if (this.selection.count || !this.rows.length) return;
		let id = "";
		try {
			id = String(this.ctx.zotero().Prefs.get("lastViewedFolder") ?? "");
		} catch {
			/* no pref */
		}
		await this.selectByID(this.getRowIndexByID(id) >= 0 ? id : this.rows[0].id);
	}
	/** select a row by its id ("L1", "C12"), opening its ancestors */
	async selectByID(id: string): Promise<boolean> {
		let i = this.getRowIndexByID(id);
		if (i < 0 && id.startsWith("C")) {
			const c = this.ctx.zotero().Collections.get(Number(id.slice(1)));
			if (c) {
				for (let p = c.parent; p; p = p.parent) this._open.add(`C${p.id}`);
				this._open.add(`L${c.libraryID}`);
				this.refresh();
				i = this.getRowIndexByID(id);
			}
		}
		if (i < 0) return false;
		this.selection.select(i);
		this.table.scrollToRow(i);
		return true;
	}
	selectLibrary = (libraryID = 1) => this.selectByID(`L${libraryID}`);
	selectCollection = (id: number) => this.selectByID(`C${id}`);
	selectWait = (i: number) => void this.selection.select(i);
	toggleOpenState(i: number) {
		const r = this.rows[i];
		if (!r?.isContainer()) return;
		if (this._open.has(r.id)) this._open.delete(r.id);
		else this._open.add(r.id);
		this.refresh();
	}
	expandAll() {
		for (const r of this.rows) if (r.isContainer()) this._open.add(r.id);
		this.refresh();
		for (const r of this.rows) if (r.isContainer()) this._open.add(r.id);
		this.refresh();
	}
	collapseAll() {
		this._open.clear();
		this.refresh();
	}
	setHighlightedRows() {}
	/** rebuild the rows from the plugin layer's collections, keeping the selection by row id */
	refresh() {
		const ids = [...this.selection.selected].map((i) => this.rows[i]?.id).filter(Boolean);
		this.build();
		const next = new Set(ids.map((id) => this.getRowIndexByID(id)).filter((i) => i >= 0));
		this.selection.selected = next;
		this.selection.focused = next.size ? [...next][0] : 0;
		this.table.invalidate();
	}
	unregister() {
		this.dead = true;
		if (this.observer) {
			try {
				this.ctx.zotero().Notifier.unregisterObserver(this.observer);
			} catch {
				/* gone already */
			}
			this.observer = null;
		}
		const el = this.table?._topDiv?.parentNode as El | null;
		if (el) unmountComponentAtNode(el);
	}

	_collectionsOf(libraryID: number, parent?: Any): Any[] {
		const Z = this.ctx.zotero();
		const list: Any[] = parent ? parent.getChildCollections() : Z.Collections.getByLibrary(libraryID).filter((c: Any) => !c.parentKey);
		return list.filter((c) => !c._erased).sort((a, b) => Z.Intl.compare(a.name, b.name));
	}
	private build() {
		const Z = this.ctx.zotero();
		const rows: CollectionTreeRow[] = [];
		const libs: Any[] = Z.Libraries.getAll();
		if (!libs.length) libs.push(Z.Libraries.get(1));
		const addCollections = (libraryID: number, parent: Any | undefined, level: number) => {
			for (const c of this._collectionsOf(libraryID, parent)) {
				const row = new CollectionTreeRow(this, "collection", c, level, libraryID);
				rows.push(row);
				if (this._open.has(row.id)) addCollections(libraryID, c, level + 1);
			}
		};
		for (const lib of libs) {
			const row = new CollectionTreeRow(this, "library", lib, 0, lib.libraryID);
			if (!this._seen.has(row.id)) {
				this._seen.add(row.id);
				this._open.add(row.id);
			}
			rows.push(row);
			if (this._open.has(row.id)) addCollections(lib.libraryID, undefined, 1);
		}
		this.rows = rows;
	}
	private _seen = new Set<string>();

	private renderRow(i: number, sel: TreeSelection, old: El | undefined, columns: Any[]): El {
		const row = this.rows[i];
		const div = rowElement(old, this.container, sel, i);
		const state = row.isContainer() ? (row.isOpen ? "open" : "closed") : null;
		div.appendChild(treeCell(i, row.name, columns[0], row.level, state, () => this.toggleOpenState(this.rows.indexOf(row))));
		div.setAttribute("aria-label", row.name);
		return div;
	}
}

function rowElement(old: El | undefined, anchor: El, sel: TreeSelection, i: number): El {
	let div: El;
	if (old) {
		div = old;
		div.innerHTML = "";
	} else {
		div = mk(anchor, "div", "row");
		const s = div.style as Any;
		s.display = "flex";
		s.flexDirection = "row";
		s.alignItems = "center";
		s.overflow = "hidden";
	}
	div.classList.toggle("selected", sel.isSelected(i));
	div.classList.toggle("focused", sel.focused === i);
	return div;
}

// ------------------------------------------------------------------------------------------------ item tree

interface ItemRowEntry {
	id: number;
	ref: Any;
	level: number;
	isOpen: boolean;
	isContainer: boolean;
}

export class ItemTreeView {
	rows: ItemRowEntry[] = [];
	collectionTreeRows: CollectionTreeRow[] = [];
	_searchItemIDs = new Set<number>();
	_filters = new Map<string, string>();
	onSelect = new Listeners();
	onRefresh = new Listeners();
	table!: VirtualizedTable;
	private message = "";
	private messageEl: El | null = null;
	private truncatedEl: El | null = null;
	private open = new Set<number>();
	private observer: string | null = null;
	private dead = false;
	private pending = false;
	private tops: Any[] = [];

	constructor(
		public ctx: TreeContext,
		private container: El,
		private opts: Any,
	) {
		const cols = [
			{ dataKey: "title", label: "Title", primary: true, flex: 5 },
			{ dataKey: "creator", label: "Creator", flex: 2, noSort: true },
			{ dataKey: "year", label: "Year", fixedWidth: true, width: 56, noSort: true },
		];
		this.table = mountTable(container, {
			id: opts.id ? `${opts.id}-items` : "item-tree",
			getRowCount: () => this.rows.length,
			multiSelect: opts.multiSelect !== false,
			staticColumns: true,
			showHeader: true,
			columns: cols,
			renderItem: (i: number, sel: TreeSelection, old: El | undefined, columns: Any[]) => this.renderRow(i, sel, old, columns),
			onSelectionChange: (sel: TreeSelection, debounce?: boolean) => {
				this.opts.onSelectionChange?.(sel, debounce);
				this.onSelect.run();
			},
			isSelectable: (i: number, selectAll?: boolean) => this.isSelectable(i, selectAll),
			onActivate: (e: unknown, indices: number[]) => {
				const r = this.rows[indices[0]];
				if (r?.isContainer) void this.toggleOpenState(indices[0]);
				this.opts.onActivate?.(e, indices);
			},
			getRowString: (i: number) => this.rows[i]?.ref?.getDisplayTitle?.() ?? "",
		});
		this.messageEl = mk(container, "div", "items-pane-message");
		const s = this.messageEl.style as Any;
		s.display = "none";
		s.padding = "8px";
		s.opacity = "0.7";
		container.appendChild(this.messageEl);
		this.truncatedEl = mk(container, "div", "items-pane-truncated");
		Object.assign(this.truncatedEl.style as Any, { display: "none", padding: "4px 8px", opacity: "0.7" });
		container.appendChild(this.truncatedEl);
		if (opts.emptyMessage) this.setItemsPaneMessage(String(opts.emptyMessage));
		try {
			this.observer = ctx.zotero().Notifier.registerObserver(
				{
					notify: (event: string) => {
						if (this.pending || this.dead || !this.collectionTreeRows.length || event === "index") return;
						this.pending = true;
						setTimeout(() => {
							this.pending = false;
							if (!this.dead) void this.refresh();
						}, 50);
					},
				},
				["item", "collection-item"],
				"itemTree",
			);
		} catch {
			/* no Notifier */
		}
	}

	/** plugins replace this (better-notes: only notes of the current search can be selected) */
	isSelectable(_index: number, _selectAll = false): boolean {
		return true;
	}
	get selection(): TreeSelection {
		return this.table.selection;
	}
	get rowCount(): number {
		return this.rows.length;
	}
	get collectionTreeRow(): CollectionTreeRow | undefined {
		return this.collectionTreeRows[0];
	}
	getRow(index: number): ItemRowEntry {
		return this.rows[index];
	}
	getRowIndexByID = (id: number) => this.rows.findIndex((r) => r.id === id);
	isContainer = (i: number) => !!this.rows[i]?.isContainer;
	isContainerOpen = (i: number) => !!this.rows[i]?.isOpen;
	getLevel = (i: number) => this.rows[i]?.level ?? 0;
	setItemsPaneMessage(msg: string) {
		this.message = msg ?? "";
		this.paintMessage();
	}
	clearItemsPaneMessage() {
		this.message = "";
		this.paintMessage();
	}
	private paintTruncated(hidden: number) {
		if (!this.truncatedEl) return;
		this.truncatedEl.textContent = hidden ? `${hidden} more items not shown: use search to narrow the list` : "";
		(this.truncatedEl.style as Any).display = hidden ? "block" : "none";
	}
	private paintMessage() {
		if (!this.messageEl) return;
		this.messageEl.textContent = this.message;
		(this.messageEl.style as Any).display = this.message ? "block" : "none";
	}
	setFilter(type: string, value: string | string[]) {
		const text = Array.isArray(value) ? value.join(" ") : String(value ?? "");
		if (text) this._filters.set(type, text);
		else this._filters.delete(type);
		this.rebuild();
	}
	async changeCollectionTreeRow(row: CollectionTreeRow) {
		return this.changeCollectionTreeRows(row ? [row] : []);
	}
	async changeCollectionTreeRows(rows: CollectionTreeRow[]) {
		this.collectionTreeRows = rows;
		this.open.clear();
		if (this.selection.count) this.selection.clearSelection();
		await this.load();
	}
	/** reload the items of the shown rows, keeping the selection */
	async refresh() {
		const keep = this.getSelectedItems(true) as number[];
		await this.load();
		await this.selectItems(keep);
	}
	refreshAndMaintainSelection = () => this.refresh();
	waitForLoad = async () => {};
	private loadSeq = 0;
	private async load() {
		const seq = ++this.loadSeq;
		const seen = new Set<number>();
		const tops: Any[] = [];
		for (const row of this.collectionTreeRows) {
			let items: Any[] = [];
			try {
				items = (await row.getItems()) ?? [];
			} catch (e) {
				this.ctx.host.log("warn", `item tree: items of ${row.id} not loaded: ${e instanceof Error ? e.message : e}`);
			}
			for (const it of items) {
				const id = it?.id;
				if (id === false || id === undefined || seen.has(id)) continue;
				seen.add(id);
				tops.push(it);
			}
			if (seq !== this.loadSeq) return; // another row was chosen while this one loaded
		}
		const cmp = this.ctx.zotero().Intl.compare;
		tops.sort((a, b) => cmp(a.getDisplayTitle?.() ?? "", b.getDisplayTitle?.() ?? ""));
		this.tops = tops;
		this.rebuild();
	}
	private matches(it: Any): boolean {
		const q = (this._filters.get("search") ?? "").trim().toLowerCase();
		if (!q) return true;
		const hay = [
			it.getDisplayTitle?.(),
			it.getField?.("firstCreator"),
			it.getField?.("year"),
			it.isNote?.() ? it.getNote?.() : "",
			...(it.getTags?.() ?? []).map((t: Any) => t.tag),
		]
			.join("\n")
			.toLowerCase();
		return q.split(/\s+/).every((w) => hay.includes(w));
	}
	private childrenOf(it: Any): Any[] {
		const Z = this.ctx.zotero();
		const ids: number[] = [...(it.getNotes?.() ?? []), ...(it.getAttachments?.() ?? [])];
		return (Z.Items.get(ids) as Any[]).filter(Boolean);
	}
	private hasChildren(it: Any): boolean {
		return !!it.isRegularItem?.() && (it.numNotes?.() ?? 0) + (it.numAttachments?.() ?? 0) > 0;
	}
	/** flatten the loaded items (and the opened parents' children) into rows */
	private rebuild() {
		const ids = new Set<number>();
		const rows: ItemRowEntry[] = [];
		let hidden = 0;
		for (const it of this.tops) {
			if (!this.matches(it)) continue;
			if (rows.length >= MAX_ROWS) {
				hidden++;
				continue;
			}
			const isOpen = this.open.has(it.id);
			rows.push({ id: it.id, ref: it, level: 0, isOpen, isContainer: this.hasChildren(it) });
			ids.add(it.id);
			if (isOpen) {
				for (const c of this.childrenOf(it)) {
					rows.push({ id: c.id, ref: c, level: 1, isOpen: false, isContainer: false });
					ids.add(c.id);
				}
			}
		}
		const keep = (this.getSelectedItems(true) as number[]) ?? [];
		this.rows = rows;
		this._searchItemIDs = ids;
		this.paintTruncated(hidden);
		const next = new Set(keep.map((id) => this.getRowIndexByID(id)).filter((i) => i >= 0));
		this.selection.selected = next;
		this.selection.focused = next.size ? [...next][0] : 0;
		this.table.invalidate();
		this.onRefresh.run();
	}
	async toggleOpenState(i: number) {
		const r = this.rows[i];
		if (!r?.isContainer) return;
		if (this.open.has(r.id)) this.open.delete(r.id);
		else {
			await r.ref.loadAllData?.();
			this.open.add(r.id);
		}
		this.rebuild();
	}
	async expandAllRows() {
		for (const it of this.tops) if (this.hasChildren(it)) (await it.loadAllData?.(), this.open.add(it.id));
		this.rebuild();
	}
	collapseAllRows() {
		this.open.clear();
		this.rebuild();
	}
	getSelectedItems(asIDs = false): Any[] {
		const list = [...this.selection.selected]
			.sort((a, b) => a - b)
			.map((i) => this.rows[i])
			.filter(Boolean);
		return list.map((r) => (asIDs ? r.id : r.ref));
	}
	getSelectedRowIDs = () => this.getSelectedItems(true);
	async selectItem(id: number | string, _expand?: boolean): Promise<boolean> {
		return this.selectItems([id]);
	}
	async selectItems(ids: (number | string)[], _noRecurse?: boolean): Promise<boolean> {
		const Z = this.ctx.zotero();
		const wanted = ids.map((x) => (typeof x === "number" ? x : (Z.Items.get(x)?.id ?? -1)));
		const idx = wanted.map((id) => this.getRowIndexByID(id)).filter((i) => i >= 0);
		if (!idx.length) return false;
		const sel = this.selection;
		sel.selected = new Set(idx);
		sel.focused = sel.pivot = idx[0];
		sel._updateTree();
		this.table.scrollToRow(idx[0]);
		return true;
	}
	unregister() {
		this.dead = true;
		if (this.observer) {
			try {
				this.ctx.zotero().Notifier.unregisterObserver(this.observer);
			} catch {
				/* gone already */
			}
			this.observer = null;
		}
		unmountComponentAtNode(this.container);
	}

	private renderRow(i: number, sel: TreeSelection, old: El | undefined, columns: Any[]): El {
		const r = this.rows[i];
		const it = r.ref;
		const div = rowElement(old, this.container, sel, i);
		const selectable = this.isSelectable(i);
		div.classList.toggle("unselectable", !selectable);
		(div.style as Any).opacity = selectable ? "" : "0.5";
		const title = String(it.getDisplayTitle?.() ?? "") || "(untitled)";
		const values = [title, String(it.getField?.("firstCreator") ?? ""), String(it.getField?.("year") ?? "")];
		columns.forEach((c, n) => {
			if (n === 0)
				div.appendChild(
					treeCell(
						i,
						values[0],
						c,
						r.level,
						r.isContainer ? (r.isOpen ? "open" : "closed") : null,
						() => void this.toggleOpenState(this.rows.indexOf(r)),
					),
				);
			else div.appendChild(renderCell(i, values[n], c));
		});
		div.setAttribute("aria-label", title);
		return div;
	}
}

// ------------------------------------------------------------------------------------------------ module objects

/** `require("chrome://zotero/content/collectionTree.js")`: the class with its static init(container, options). */
export function createCollectionTreeModule(ctx: TreeContext) {
	return {
		init: async (container: El, opts: Any = {}) => new CollectionTreeView(ctx, container, opts),
	};
}
/** `require("chrome://zotero/content/itemTree.js")` (and collectionViewItemTree.js, its newer name). */
export function createItemTreeModule(ctx: TreeContext) {
	return {
		init: async (container: El, opts: Any = {}) => new ItemTreeView(ctx, container, opts),
	};
}
