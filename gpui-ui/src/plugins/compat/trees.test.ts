// bun test src/plugins/compat/trees.test.ts -- the collection tree and item tree stand-ins over a small fake Zotero layer, driven the way
// better-notes' note picker does (CollectionTree.init / ItemTree.init, selection, changeCollectionTreeRows, isSelectable, setFilter).
import { describe, expect, test } from "bun:test";
import type { PluginElement, PluginHostServices } from "../contract";
import { createPluginDocument } from "../dom/document";
import { DomEvent } from "../dom/nodes";
import { compatRequire, type TreeContext } from "./index";

type Any = any;

class FakeItem {
	_notes: number[] = [];
	constructor(
		public id: number,
		public type: string,
		public title: string,
		public text = "",
		public creator = "",
		public date = "",
	) {}
	isNote = () => this.type === "note";
	isRegularItem = () => this.type === "journalArticle";
	getDisplayTitle = () => this.title;
	getNote = () => this.text;
	getTags = () => [];
	getField = (f: string) => (f === "firstCreator" ? this.creator : f === "year" ? this.date : "");
	getNotes = () => this._notes;
	getAttachments = () => [];
	numNotes = () => this._notes.length;
	numAttachments = () => 0;
	loadAllData = async () => {};
}
class FakeCollection {
	_erased = false;
	constructor(
		public id: number,
		public name: string,
		public parentKey: string | false,
		public libraryID: number,
		public items: FakeItem[],
		private all: () => FakeCollection[],
	) {}
	get key() {
		return `K${this.id}`;
	}
	get parent() {
		return this.all().find((c) => c.key === this.parentKey);
	}
	getChildCollections = () => this.all().filter((c) => c.parentKey === this.key);
	hasChildCollections = () => this.getChildCollections().length > 0;
	getChildItems = async () => this.items;
}

function setup() {
	const doc = createPluginDocument({ kind: "html" });
	const container = doc.createElement("div");
	doc.documentElement.appendChild(container);
	const note1 = new FakeItem(1, "note", "Alpha note", "alpha body");
	const note2 = new FakeItem(2, "note", "Beta note", "beta body");
	const paper = new FakeItem(3, "journalArticle", "A paper", "", "Smith et al.", "2020");
	const kid = new FakeItem(4, "note", "Paper note", "kid");
	paper._notes = [4];
	const all: FakeCollection[] = [];
	all.push(
		new FakeCollection(10, "Zebra", false, 1, [note2], () => all),
		new FakeCollection(11, "Inner", "K10", 1, [note1, kid], () => all),
		new FakeCollection(12, "Apple", false, 1, [], () => all),
	);
	const observers: Any[] = [];
	const byId = new Map<number, FakeItem>([note1, note2, paper, kid].map((i) => [i.id, i]));
	const zotero: Any = {
		Libraries: {
			getAll: () => [{ libraryID: 1, name: "My Library", editable: true }],
			get: () => ({ libraryID: 1, name: "My Library" }),
		},
		Collections: { getByLibrary: () => all, get: (id: number) => all.find((c) => c.id === id) },
		Items: {
			getAll: async () => [note1, note2, paper],
			get: (ids: Any) => (Array.isArray(ids) ? ids.map((i) => byId.get(i)).filter(Boolean) : (byId.get(ids) ?? false)),
		},
		Intl: { compare: (a: string, b: string) => a.localeCompare(b) },
		Prefs: { get: () => undefined },
		Notifier: {
			registerObserver: (o: Any) => (observers.push(o), `obs${observers.length}`),
			unregisterObserver: (k: string) => void observers.splice(Number(k.slice(3)) - 1, 1, { notify() {} }),
		},
	};
	const ctx: TreeContext = { zotero: () => zotero, host: { log() {} } as unknown as PluginHostServices };
	const CollectionTree = compatRequire("chrome://zotero/content/collectionTree.js", ctx) as Any;
	const ItemTree = compatRequire("chrome://zotero/content/itemTree.js", ctx) as Any;
	const mount = (id: string) => {
		const c = doc.createElement("div");
		c.id = id;
		container.appendChild(c);
		return c as PluginElement;
	};
	return { doc, container, zotero, CollectionTree, ItemTree, mount, ctx, notes: { note1, note2, paper, kid } };
}
const click = (el: PluginElement) => el.dispatchEvent(new DomEvent("click", { bubbles: true, cancelable: true }));
const rows = (c: PluginElement) => c.querySelectorAll(".row");
const text = (e: PluginElement) => (e.textContent ?? "").replace(/s+/g, " ").trim();
const wait = (ms = 5) => new Promise((r) => setTimeout(r, ms));

describe("window.require of the trees", () => {
	test("collectionTree.js, itemTree.js and collectionViewItemTree.js resolve with a context and share one module", () => {
		const { ctx, CollectionTree, ItemTree } = setup();
		expect(typeof CollectionTree.init).toBe("function");
		expect(compatRequire("chrome://zotero/content/collectionViewItemTree.js", ctx)).toBe(ItemTree);
		expect(compatRequire("chrome://zotero/content/itemTree.js", ctx)).toBe(ItemTree);
	});
});

describe("CollectionTree", () => {
	test("draws the library and its top-level collections (sorted), opens them, and reports selection", async () => {
		const { CollectionTree, mount } = setup();
		const el = mount("collections");
		let changes = 0;
		const view = await CollectionTree.init(el, { onSelectionChange: () => changes++ });
		view.hideSources = ["duplicates", "trash", "feeds"];
		await view.makeVisible();
		expect(rows(el).map((r) => text(r))).toEqual(["▾My Library", "Apple", "▸Zebra"]);
		// makeVisible selected the library row, so the plugin's handler ran
		expect(changes).toBe(1);
		expect(view.selection.count).toBe(1);
		expect(view.getRow(0).isLibrary(true)).toBe(true);
		expect(view.getRow(0).id).toBe("L1");
		// open Zebra by its twisty: the child appears, the selection stays on the library
		click(rows(el)[2].querySelector(".twisty")!);
		expect(rows(el).map((r) => text(r))).toEqual(["▾My Library", "Apple", "▾Zebra", "Inner"]);
		expect([...view.selection.selected]).toEqual([0]);
		expect(view.rowCount).toBe(4);
		// click a collection row
		click(rows(el)[3]);
		const row = view.selectedTreeRow;
		expect(row.isCollection()).toBe(true);
		expect(row.id).toBe("C11");
		expect(row.ref.name).toBe("Inner");
		expect(row.libraryID).toBe(1);
		expect(view.getSelectedCollection(true)).toBe(11);
		expect(changes).toBeGreaterThan(1);
	});

	test("selectByID opens the ancestors; runListeners calls onSelect listeners; unregister empties the container", async () => {
		const { CollectionTree, mount } = setup();
		const el = mount("c2");
		const view = await CollectionTree.init(el, {});
		let heard = 0;
		view.onSelect.addListener(() => heard++);
		expect(await view.selectByID("C11")).toBe(true);
		expect(view.selectedTreeRow.name).toBe("Inner");
		view.runListeners("select");
		expect(heard).toBe(1);
		expect(await view.selectByID("C99")).toBe(false);
		view.unregister();
		expect(el.childNodes.length).toBe(0);
	});
});

describe("ItemTree", () => {
	test("changeCollectionTreeRows lists the items of the rows, sorted; isSelectable can be replaced; getSelectedItems", async () => {
		const { CollectionTree, ItemTree, mount, notes } = setup();
		const itemsEl = mount("items");
		const collEl = mount("cols");
		let selected = 0;
		const items = await ItemTree.init(itemsEl, { onSelectionChange: () => selected++, emptyMessage: "Loading…" });
		const cols = await CollectionTree.init(collEl, {});
		expect(itemsEl.querySelector(".items-pane-message")!.textContent).toBe("Loading…");
		await items.changeCollectionTreeRows([cols.getRow(0)]);
		items.clearItemsPaneMessage();
		expect(rows(itemsEl).map((r) => text(r))).toEqual(["▸A paperSmith et al.2020", "Alpha note", "Beta note"]);
		expect(items.collectionTreeRow.id).toBe("L1");
		expect(items._searchItemIDs.has(notes.note1.id)).toBe(true);
		// the picker restricts selection to notes
		items.isSelectable = (i: number) => items.getRow(i).ref.isNote();
		items.table.invalidate();
		expect(rows(itemsEl)[0].classList.contains("unselectable")).toBe(true);
		click(rows(itemsEl)[0]); // not selectable: ignored
		expect(items.selection.count).toBe(0);
		click(rows(itemsEl)[2]);
		expect(items.getSelectedItems(true)).toEqual([2]);
		expect(items.getSelectedItems()[0]).toBe(notes.note2);
		expect(selected).toBe(1);
		// selecting by id from outside, and clearSelection
		await items.selectItems([1]);
		expect(items.getSelectedItems(true)).toEqual([1]);
		items.selection.clearSelection();
		expect(items.getSelectedItems().length).toBe(0);
	});

	test("a collection row shows only its items; opening a parent shows its child notes; setFilter searches", async () => {
		const { CollectionTree, ItemTree, mount } = setup();
		const itemsEl = mount("i2");
		const cols = await CollectionTree.init(mount("c3"), {});
		const items = await ItemTree.init(itemsEl, {});
		await items.changeCollectionTreeRow(cols.getRow(0));
		click(rows(itemsEl)[0].querySelector(".twisty")!);
		await wait();
		expect(rows(itemsEl).length).toBe(4);
		expect(text(rows(itemsEl)[1])).toBe("Paper note");
		items.collapseAllRows();
		expect(rows(itemsEl).length).toBe(3);
		items.setFilter("search", "beta");
		expect(rows(itemsEl).map((r) => text(r))).toEqual(["Beta note"]);
		expect(items._searchItemIDs.size).toBe(1);
		items.setFilter("search", "");
		expect(rows(itemsEl).length).toBe(3);
		// a collection (with the plugin's patched getItems, as better-notes does)
		const zebra = cols.getRow(2);
		const orig = zebra.getItems.bind(zebra);
		zebra.getItems = async () => (await orig()).filter((i: Any) => i.isNote());
		await items.changeCollectionTreeRows([zebra]);
		expect(rows(itemsEl).map((r) => text(r))).toEqual(["Beta note"]);
	});
});
