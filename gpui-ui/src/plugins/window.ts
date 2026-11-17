// The app objects of Zotero's main window that plugins reach through `window` (ZoteroPane, Zotero_Tabs, ZoteroContextPane), as
// stand-ins over Zinc's state (PluginUiHooks). Partial: selection, the shown collection and library, selecting items and opening an
// attachment work; the item tree's own API (itemsView), tabs other than the library, notes in tabs and the context pane do not.
import type { ItemRow } from "../contracts";
import type { PluginDocument, PluginHostServices, ZoteroGlobal } from "./contract";
import { zoteroInternalsEx } from "./zotero/index";

type Obj = Record<string, any>;
const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null;

/** Extra app state the window objects use, beyond the contract's PluginUiHooks. */
export interface WindowAppHooks {
	/** the list row of a key when the list has it (gives a synchronous Zotero.Item for a selection not loaded yet) */
	rowOf?(key: string): ItemRow | undefined;
}

export function createWindowObjects(zotero: ZoteroGlobal, host: PluginHostServices, doc: PluginDocument, app: WindowAppHooks = {}) {
	const internals = () => zoteroInternalsEx(zotero);
	const items = () => zotero.Items as Obj;

	/** Zotero.Item for a key: the cached one, else one built from the list row, else a bare row */
	const itemOf = (key: string): unknown => {
		const cached = internals().itemByKey(key);
		if (cached) return cached;
		const row = app.rowOf?.(key) ?? ({ key, itemType: "journalArticle", title: "" } as ItemRow);
		return internals().itemFromRow(row);
	};
	const selectedItems = () => host.ui.selectedItemKeys().map(itemOf);
	/** Zotero.Item ids or objects to keys (plugins pass either) */
	const keyOf = (idOrItem: unknown): string | null => {
		if (isObj(idOrItem) && typeof idOrItem.key === "string") return idOrItem.key;
		try {
			const it = items().get(idOrItem);
			return isObj(it) && typeof it.key === "string" ? it.key : null;
		} catch {
			return null;
		}
	};
	const collectionOf = () => {
		const key = host.ui.selectedCollectionKey();
		if (!key) return null;
		try {
			return (zotero.Collections as Obj).getByLibraryAndKey(host.ui.libraryId(), key) || null;
		} catch {
			return null;
		}
	};
	const treeRow = () => {
		const coll = collectionOf();
		const lib = host.ui.libraryId();
		const is = (kind: string) => () => (coll ? kind === "collection" : kind === "library");
		return {
			id: coll ? `C${coll.id}` : `L${lib}`,
			ref: coll ?? (zotero.Libraries as Obj).get(lib),
			type: coll ? "collection" : "library",
			libraryID: lib,
			editable: true,
			filesEditable: true,
			isLibrary: () => !coll,
			isCollection: is("collection"),
			isSearch: () => false,
			isGroup: () => lib !== 1 && !coll,
			isTrash: () => false,
			isFeed: () => false,
			isFeeds: () => false,
			isDuplicates: () => false,
			isUnfiled: () => false,
			isRetracted: () => false,
			isPublications: () => false,
			isShare: () => false,
			isBucket: () => false,
			isSearchMode: () => false,
			visibilityGroup: "default",
		};
	};
	const selectKeys = (keys: (string | null)[]) => {
		const first = keys.find((k): k is string => !!k);
		if (first) host.ui.selectItem(first); // Zinc's list has one way in from outside: select (and reveal) a single item
		return !!first;
	};

	const itemsView = {
		get selection() {
			const n = host.ui.selectedItemKeys().length;
			return { count: n, focused: n ? 0 : -1, selected: new Set(n ? [0] : []), isSelected: (i: number) => i === 0 && n > 0 };
		},
		getSelectedItems: (asIDs?: boolean) => {
			const list = selectedItems();
			return asIDs ? list.map((i) => (i as Obj).id) : list;
		},
		getSelectedObjects: () => selectedItems(),
		selectItem: (id: unknown) => selectKeys([keyOf(id)]),
		selectItems: (ids: unknown[]) => selectKeys((ids ?? []).map(keyOf)),
		refresh: () => Promise.resolve(),
		refreshAndMaintainSelection: () => Promise.resolve(),
		onSelect: { addListener() {}, removeListener() {} },
		onRefresh: { addListener() {}, removeListener() {} },
		waitForLoad: () => Promise.resolve(),
		get rowCount() {
			return host.ui.selectedItemKeys().length;
		},
	};

	/** Zotero's <item-details> custom element (plugins reach into its header and editable title): the #zotero-view-item anchor with
	 *  an empty header. Zinc's own item pane is not plugin DOM, so whatever a plugin adds or watches here never shows. */
	const itemDetails = () => {
		const el = doc.getElementById("zotero-view-item") as (Obj & ReturnType<PluginDocument["createElement"]>) | null;
		if (el && !el._header) el._header = doc.createXULElement("pane-header"); // detached: not part of what plugins injected
		return el;
	};

	const ZoteroPane = {
		document: doc,
		itemsView,
		itemPane: {
			get _itemDetails() {
				return itemDetails();
			},
			get data() {
				return selectedItems();
			},
			mode: "item",
			render: () => {},
		},
		collectionsView: {
			get selectedTreeRow() {
				return treeRow();
			},
			getSelectedCollection: (asID?: boolean) => {
				const c = collectionOf();
				return c ? (asID ? c.id : c) : false;
			},
			selectByID: () => Promise.resolve(false),
			onSelect: { addListener() {}, removeListener() {} },
		},
		getSelectedItems: (asIDs?: boolean) => itemsView.getSelectedItems(asIDs),
		getSelectedCollection: (asID?: boolean) => {
			const c = collectionOf();
			return c ? (asID ? c.id : c) : undefined;
		},
		getSelectedSavedSearch: () => false,
		getSelectedLibraryID: () => host.ui.libraryId(),
		getSelectedGroup: () => false,
		getCollectionTreeRow: () => treeRow(),
		selectItem: (id: unknown) => Promise.resolve(selectKeys([keyOf(id)])),
		selectItems: (ids: unknown[]) => Promise.resolve(selectKeys((ids ?? []).map(keyOf))),
		viewAttachment: (id: unknown) => {
			const key = keyOf(Array.isArray(id) ? id[0] : id);
			if (key && host.ui.openAttachment) host.ui.openAttachment(key);
		},
		viewPDF: (id: unknown) => ZoteroPane.viewAttachment(id),
		loadURI: (url: string) => host.ui.openUrl(url),
		canEdit: () => true,
		canEditFiles: () => true,
		canEditLibrary: () => true,
		// the UI Zinc owns: accepted and ignored
		updateItemPane: () => {},
		updateToolbarPosition: () => {},
		updateLayoutConstraints: () => {},
		buildItemContextMenu: () => Promise.resolve(),
		buildCollectionContextMenu: () => Promise.resolve(),
		setVirtual: () => Promise.resolve(),
		refreshFeed: () => Promise.resolve(),
		openNote: () => host.ui.notify("Opening a note from a plugin is not supported in Zinc", "info"),
		openNoteWindow: () => host.ui.notify("Opening a note from a plugin is not supported in Zinc", "info"),
		newNote: () => Promise.reject(new Error("ZoteroPane.newNote is not supported in Zinc")),
		newCollection: () => Promise.reject(new Error("ZoteroPane.newCollection is not supported in Zinc")),
	};

	/** Zinc's tabs are not exposed to plugins: they see the library tab only */
	const libraryTab = { id: "zotero-pane", type: "library", title: "My Library", data: {} };
	const Zotero_Tabs = {
		selectedID: "zotero-pane",
		selectedType: "library",
		selectedIndex: 0,
		_tabs: [libraryTab],
		get tabs() {
			return [libraryTab];
		},
		get deck() {
			return doc.getElementById("tabs-deck");
		},
		select: () => {},
		close: () => {},
		getTabIDByItemID: () => null,
		getTabInfo: (id?: string) => (!id || id === "zotero-pane" ? libraryTab : undefined),
		_getTab: (id: string) => (id === "zotero-pane" ? { tab: libraryTab, tabIndex: 0 } : { tab: null, tabIndex: -1 }),
		getState: () => [libraryTab],
		add: () => {
			throw new Error("Zotero_Tabs.add is not supported in Zinc");
		},
	};
	const ZoteroContextPane = {
		activeEditor: null,
		getActiveEditor: () => null,
		splitter: null,
		togglePane: () => {},
		update: () => {},
	};
	return { ZoteroPane, Zotero_Tabs, ZoteroContextPane };
}
