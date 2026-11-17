// Stand-in for Zotero's `components/virtualized-table` (chrome/content/zotero/components/virtualized-table.jsx) over the plugin DOM.
// Same public surface plugins rely on (props, ref instance: invalidate / invalidateRow / forceUpdate / scrollToRow / selection, and the
// statics makeRowRenderer / renderCell / renderCheckboxCell), but it renders EVERY row (no windowing): meant for settings-sized tables.
// Selection changes repaint only the rows that changed; invalidate() is O(rows).
import type { PluginDocument, PluginElement, PluginEvent, PluginNode } from "../contract";
import { Component } from "./react";
import { currentDocument, withDocument } from "./doc";
import type { SelfMounting } from "./react-dom";

type Props = Record<string, any>;
type Column = Record<string, any>;
type El = PluginElement;
type Sel = TreeSelection;

const make = (tag: string, cls?: string): El => {
	const e = currentDocument().createElement(tag);
	if (cls) e.className = cls;
	return e;
};

const SELECTED_BG = "var(--accent-blue, #4072e5)";
const SELECTED_FG = "var(--accent-white, #ffffff)";
const DEFAULT_ROW_HEIGHT = 24;

/** flex / fixed-width style of a column, shared by header cells and body cells so they line up */
function sizeColumn(el: El, column: Column): void {
	const s = el.style as Record<string, string>;
	s.minWidth = "0";
	s.overflow = "hidden";
	s.textOverflow = "ellipsis";
	s.whiteSpace = "nowrap";
	if (column.fixedWidth && typeof column.width === "number") s.flex = `0 0 ${column.width}px`;
	else s.flex = `${column.flex ?? column.width ?? 1} 1 0px`;
}

export function formatColumnName(column: Column): string {
	return String(column.label ?? "");
}

export function renderCell(_index: number, data: unknown, column?: Column): El {
	const span = make("span", `cell ${column?.className ?? ""}`.trim());
	if (column) sizeColumn(span, column);
	else (span.style as Record<string, string>).flex = "1 1 0px";
	(span.style as Record<string, string>).padding = "0 4px";
	if (data && typeof data === "object" && "text" in (data as object)) span.textContent = String((data as { text: unknown }).text ?? "");
	else span.textContent = data == null ? "" : String(data);
	return span;
}

export function renderCheckboxCell(_index: number, data: unknown, column?: Column): El {
	const span = make("span", `cell checkbox ${column?.className ?? ""}`.trim());
	if (column) sizeColumn(span, column);
	(span.style as Record<string, string>).padding = "0 4px";
	span.setAttribute("role", "checkbox");
	span.setAttribute("aria-checked", String(!!data));
	span.textContent = data ? "✓" : "";
	return span;
}

function renderButtonCell(index: number, data: Props, column: Column): El {
	const span = make("span", `cell ${column.className ?? ""} clickable`.trim());
	sizeColumn(span, column);
	span.setAttribute("role", "button");
	span.textContent = String(data?.iconKey ?? "●");
	span.addEventListener("click", (e) => data?.onClick?.(index, e));
	return span;
}

export function makeRowRenderer(getRowData: (index: number) => Props) {
	return function (index: number, selection: Sel, oldDiv: El | undefined, columns: Column[]): El {
		let div: El;
		if (oldDiv) {
			div = oldDiv;
			div.innerHTML = "";
		} else {
			div = make("div", "row");
			const s = div.style as Record<string, string>;
			s.display = "flex";
			s.flexDirection = "row";
			s.alignItems = "center";
		}
		div.classList.toggle("selected", selection.isSelected(index));
		div.classList.toggle("focused", selection.focused === index);
		const rowData = getRowData(index) ?? {};
		div.classList.toggle("highlighted", !!rowData.highlighted);
		let aria = "";
		if (columns?.length) {
			for (const column of columns) {
				if (column.hidden) continue;
				const value = rowData[column.dataKey];
				if (column.type === "checkbox") div.appendChild(renderCheckboxCell(index, value, column));
				else if (column.type === "button") div.appendChild(renderButtonCell(index, value, column));
				else div.appendChild(renderCell(index, value, column));
				aria +=
					typeof value === "string" || typeof value === "number"
						? `${formatColumnName(column)}: ${value} `
						: `${formatColumnName(column)} `;
			}
		} else div.appendChild(renderCell(index, rowData));
		div.setAttribute("aria-label", aria);
		return div;
	};
}

// ------------------------------------------------------------------------------------------------ selection

/** Zotero's TreeSelection: a set of selected row indices plus focus and a range pivot. */
export class TreeSelection {
	selected = new Set<number>();
	focused = 0;
	pivot = 0;
	private _suppressed = false;
	/** @internal what the rows currently show */
	_shownSelected = new Set<number>();
	_shownFocused = -1;
	constructor(private _tree: VirtualizedTable) {}
	get count(): number {
		return this.selected.size;
	}
	get selectEventsSuppressed(): boolean {
		return this._suppressed;
	}
	set selectEventsSuppressed(v: boolean) {
		this._suppressed = v;
		if (!v) this._updateTree();
	}
	isSelected(index: number): boolean {
		return this.selected.has(index);
	}
	clearSelection(): void {
		this.selected = new Set();
		this._updateTree();
	}
	select(index: number, shouldDebounce = false): void {
		this.selected = new Set([index]);
		this.focused = this.pivot = index;
		this._updateTree(shouldDebounce);
	}
	toggleSelect(index: number): void {
		if (this.selected.has(index)) this.selected.delete(index);
		else this.selected.add(index);
		this.focused = this.pivot = index;
		this._updateTree();
	}
	rangedSelect(from: number, to: number, augment = false): void {
		const next = augment ? new Set(this.selected) : new Set<number>();
		for (let i = Math.min(from, to); i <= Math.max(from, to); i++) next.add(i);
		this.selected = next;
		this.focused = to;
		this._updateTree();
	}
	shiftSelect(index: number, augment = false): void {
		this.rangedSelect(this.pivot, index, augment);
	}
	selectAll(): void {
		const n = this._tree.rowCount();
		this.selected = new Set(Array.from({ length: n }, (_, i) => i));
		this._updateTree();
	}
	/** Repaint the rows whose state changed, then tell the table's owner. */
	_updateTree(shouldDebounce = false): void {
		this._tree._syncSelectionRows();
		if (!this._suppressed) this._tree.props.onSelectionChange?.(this, shouldDebounce);
	}
}

// ------------------------------------------------------------------------------------------------ the table

export class VirtualizedTable extends Component<Props> implements SelfMounting {
	static defaultProps = { columns: [], showHeader: false, multiSelect: true, staticColumns: false, linesPerRow: 1 };
	static makeRowRenderer = makeRowRenderer;
	static renderCell = renderCell;
	static renderCheckboxCell = renderCheckboxCell;
	static formatColumnName = formatColumnName;
	static TreeSelection = TreeSelection;

	declare props: Props;
	selection: TreeSelection;
	_topDiv: El | null = null;
	private doc: PluginDocument | null = null;
	private headerEl: El | null = null;
	private listEl: El | null = null;
	private rows: El[] = [];
	private wired = new WeakSet<El>();
	private rowHeight = DEFAULT_ROW_HEIGHT;

	constructor(props: Props) {
		super(props);
		this.selection = new TreeSelection(this);
	}

	rowCount(): number {
		return Math.max(0, Number(this.props.getRowCount?.() ?? 0) | 0);
	}
	private columns(): Column[] {
		return (this.props.columns as Column[]) ?? [];
	}
	private visibleColumns(): Column[] {
		return this.columns().filter((c) => !c.hidden);
	}

	// ---- mounting ----
	zinMount(parent: PluginNode, before: PluginNode | null, doc: PluginDocument): PluginNode[] {
		this.doc = doc;
		withDocument(doc, () => {
			const root = make("div", "virtualized-table focus-states-target" + (this.props.multiSelect ? " multi-select" : ""));
			if (this.props.id) root.id = String(this.props.id);
			root.setAttribute("tabindex", "0");
			root.setAttribute("role", this.props.role ?? "grid");
			const rs = root.style as Record<string, string>;
			Object.assign(rs, {
				display: "flex",
				flexDirection: "column",
				flex: "1 1 auto",
				minHeight: "0",
				width: "100%",
				height: "100%",
			});
			if (this.props.hide) rs.display = "none";
			root.addEventListener("keydown", (e) => this.onKeyDown(e));
			if (this.props.onKeyUp) root.addEventListener("keyup", (e) => this.props.onKeyUp(e));
			if (this.props.onFocus) root.addEventListener("focus", (e) => this.props.onFocus(e));
			const list = make("div", "virtualized-table-body");
			Object.assign(list.style as Record<string, string>, {
				flex: "1 1 0px",
				minHeight: "0",
				overflowY: "auto",
				display: "flex",
				flexDirection: "column",
			});
			list.setAttribute("tabindex", "-1");
			root.appendChild(list);
			this.listEl = list;
			this._topDiv = root;
			this.buildHeader();
			parent.insertBefore(root, before);
			this.invalidate();
		});
		return [this._topDiv as PluginNode];
	}
	componentWillUnmount(): void {
		this._topDiv?.remove();
		this._topDiv = this.listEl = this.headerEl = null;
		this.rows = [];
	}
	/** run `fn` with the table's document active (callers outside zinMount: invalidate from a plugin timer) */
	private within<T>(fn: () => T): T {
		return withDocument(this.doc, fn);
	}

	// ---- header ----
	private buildHeader(): void {
		if (!this._topDiv) return;
		this.headerEl?.remove();
		this.headerEl = null;
		const cols = this.columns();
		if (!cols.length || !this.props.showHeader) return;
		const header = make("div", "virtualized-table-header" + (this.props.staticColumns ? " static-columns" : ""));
		Object.assign(header.style as Record<string, string>, {
			display: "flex",
			flexDirection: "row",
			flex: "0 0 auto",
			alignItems: "center",
			height: `${DEFAULT_ROW_HEIGHT}px`,
			fontWeight: "600",
			borderBottom: "1px solid var(--fill-quarternary, #c8c8c8)",
		});
		header.setAttribute("role", "row");
		cols.forEach((column, index) => {
			if (column.hidden) return;
			const cell = make("div", `cell ${column.className ?? ""}`.trim());
			sizeColumn(cell, column);
			(cell.style as Record<string, string>).padding = "0 4px";
			cell.setAttribute("role", "columnheader");
			const dir = column.sortDirection;
			cell.textContent = formatColumnName(column) + (!column.iconLabel && dir ? (dir > 0 ? " ▲" : " ▼") : "");
			if (this.props.onColumnSort && !column.noSort)
				cell.addEventListener("click", () => this.props.onColumnSort(index, column.sortDirection ? -column.sortDirection : 1));
			header.appendChild(cell);
		});
		this._topDiv.insertBefore(header, this.listEl);
		this.headerEl = header;
	}

	// ---- rows ----
	private renderRow(i: number): El {
		const old = this.rows[i];
		const cols = this.visibleColumns();
		let el: El;
		if (this.props.renderItem) el = this.props.renderItem(i, this.selection, old, this.columns());
		else if (this.props.getRowData) el = makeRowRenderer(this.props.getRowData)(i, this.selection, old, this.columns());
		else {
			el = old ?? make("div", "row");
			el.textContent = String(this.props.getRowString?.(i) ?? "");
		}
		void cols;
		this.decorate(el, i);
		if (el !== old) {
			if (old && old.parentNode === this.listEl) this.listEl?.insertBefore(el, old);
			else this.listEl?.appendChild(el);
			old?.remove();
		}
		this.rows[i] = el;
		return el;
	}
	/** state classes, default geometry and the pointer handlers every row needs */
	private decorate(el: El, i: number): void {
		const sel = this.selection.isSelected(i);
		el.classList.toggle("selected", sel);
		el.classList.toggle("focused", this.selection.focused === i);
		el.setAttribute("data-index", String(i));
		el.setAttribute("role", "row");
		el.setAttribute("aria-selected", String(sel));
		if (this.props.id) el.id = `${this.props.id}-row-${i}`;
		const s = el.style as Record<string, string>;
		if (!s.height) s.height = `${this.rowHeightValue()}px`;
		s.flex = "0 0 auto";
		s.backgroundColor = sel ? SELECTED_BG : "";
		s.color = sel ? SELECTED_FG : "";
		if (!this.wired.has(el)) {
			this.wired.add(el);
			el.addEventListener("click", (e) => this.onRowClick(e, el));
			el.addEventListener("dblclick", (e) => this.onRowDoubleClick(e, el));
		}
	}
	private rowHeightValue(): number {
		try {
			const h = this.props.getRowHeight?.(this);
			if (typeof h === "number" && h > 0) return (this.rowHeight = h);
		} catch {}
		return this.rowHeight;
	}
	private indexOf(el: El): number {
		const n = Number(el.getAttribute("data-index"));
		return Number.isInteger(n) ? n : -1;
	}
	private onRowClick(e: PluginEvent, el: El): void {
		const i = this.indexOf(el);
		if (i < 0 || this.props.isSelectable?.(i) === false) return;
		const ev = e as PluginEvent & { shiftKey?: boolean; ctrlKey?: boolean; metaKey?: boolean };
		const accel = !!(ev.ctrlKey || ev.metaKey);
		this._topDiv && (this._topDiv as unknown as { focus?: () => void }).focus?.();
		const sel = this.selection;
		if (this.props.multiSelect && ev.shiftKey) sel.shiftSelect(i, accel);
		else if (this.props.multiSelect && accel) sel.toggleSelect(i);
		else if (!(sel.count === 1 && sel.isSelected(i))) sel.select(i);
		else sel.focused = sel.pivot = i;
	}
	private onRowDoubleClick(e: PluginEvent, el: El): void {
		const i = this.indexOf(el);
		if (i < 0) return;
		if (!this.selection.isSelected(i)) this.selection.select(i);
		this.props.onActivate?.(e, [...this.selection.selected]);
	}

	/** @internal repaint rows whose selected / focused state differs from what they show */
	_syncSelectionRows(): void {
		const sel = this.selection;
		this.within(() => {
			const dirty = new Set<number>();
			for (const i of sel.selected) if (!sel._shownSelected.has(i)) dirty.add(i);
			for (const i of sel._shownSelected) if (!sel.selected.has(i)) dirty.add(i);
			if (sel._shownFocused !== sel.focused) {
				dirty.add(sel._shownFocused);
				dirty.add(sel.focused);
			}
			sel._shownSelected = new Set(sel.selected);
			sel._shownFocused = sel.focused;
			for (const i of dirty) if (this.rows[i]) this.renderRow(i);
		});
	}

	// ---- keyboard ----
	private onKeyDown(e: PluginEvent): void {
		if (this.props.onKeyDown && this.props.onKeyDown(e) === false) return;
		const ev = e as PluginEvent & { key?: string; shiftKey?: boolean; ctrlKey?: boolean; metaKey?: boolean };
		const sel = this.selection;
		const n = this.rowCount();
		const accel = !!(ev.ctrlKey || ev.metaKey);
		const move = (to: number) => {
			if (n === 0) return;
			const i = Math.max(0, Math.min(n - 1, to));
			if (this.props.multiSelect && ev.shiftKey) sel.shiftSelect(i, accel);
			else if (this.props.multiSelect && accel) {
				sel.focused = i;
				sel._updateTree();
			} else sel.select(i);
			this.scrollToRow(i);
			ev.preventDefault?.();
		};
		switch (ev.key) {
			case "ArrowUp":
				return move(sel.focused - 1);
			case "ArrowDown":
				return move(sel.focused + 1);
			case "Home":
				return move(0);
			case "End":
				return move(n - 1);
			case "PageUp":
				return move(sel.focused - 10);
			case "PageDown":
				return move(sel.focused + 10);
			case "a":
			case "A":
				if (accel && this.props.multiSelect) {
					sel.selectAll();
					ev.preventDefault?.();
				}
				return;
			case " ":
				if (accel && n) {
					sel.toggleSelect(sel.focused);
					ev.preventDefault?.();
				}
				return;
			case "Enter":
				if (this.props.onActivate) {
					this.props.onActivate(e, [...sel.selected]);
					ev.preventDefault?.();
				}
				return;
		}
	}

	// ---- public API (what plugins call on the ref instance) ----
	/** Re-read getRowCount and repaint every row; drops selection of rows that no longer exist. */
	invalidate(): void {
		if (!this.listEl) return;
		this.within(() => {
			const n = this.rowCount();
			for (let i = this.rows.length - 1; i >= n; i--) this.rows[i]?.remove();
			this.rows.length = Math.min(this.rows.length, n);
			const sel = this.selection;
			for (const i of [...sel.selected]) if (i >= n) sel.selected.delete(i);
			if (sel.focused >= n) sel.focused = Math.max(0, n - 1);
			sel._shownSelected = new Set(sel.selected);
			sel._shownFocused = sel.focused;
			this.rowHeightValue();
			for (let i = 0; i < n; i++) this.renderRow(i);
		});
	}
	rerender = (): void => this.invalidate();
	invalidateRow(index: number): void {
		if (!this.listEl || index < 0 || index >= this.rowCount()) return;
		this.within(() => this.renderRow(index));
	}
	invalidateRange(start: number, end: number): void {
		for (let i = Math.max(0, start); i <= end; i++) this.invalidateRow(i);
	}
	/** React's forceUpdate: rebuild the header from the current columns and repaint the rows. */
	override forceUpdate(cb?: () => void): void {
		this.within(() => this.buildHeader());
		this.invalidate();
		cb?.();
	}
	getRowElement(index: number): El | null {
		return this.rows[index] ?? null;
	}
	scrollToRow(index: number): void {
		const el = this.rows[index] as unknown as { scrollIntoView?: (o?: unknown) => void } | undefined;
		if (el?.scrollIntoView) el.scrollIntoView({ block: "nearest" });
		else if (this.listEl) (this.listEl as unknown as { scrollTop: number }).scrollTop = index * this.rowHeightValue();
	}
	focus(): void {
		(this._topDiv as unknown as { focus?: () => void } | null)?.focus?.();
	}
	get rowsElement(): El | null {
		return this.listEl;
	}
	/** Zotero's tree API sometimes asks for the whole table to repaint after a size change */
	updateFontSize(): void {}
	updateCustomRowHeights(): void {
		this.invalidate();
	}
	render(): unknown {
		return null;
	}
}

// module.exports of the real file is the class itself with these hung off it
export const VirtualizedTree = VirtualizedTable;
export default VirtualizedTable;
