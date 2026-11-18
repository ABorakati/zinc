// Zotero.MenuManager: registerMenu({ menuID, pluginID, target, menus }) mapped onto Zinc's action registries.
//   main/library/item         -> registerItemAction (right-click menu of the list); onShowing runs when the menu is built
//   main/library/collection   -> registerCollectionAction
//   main/menubar/tools        -> registerAppAction, menu "tools"
//   main/library/addNote | addAttachment -> registerAppAction, menu "add" (the toolbar's + menu)
//   main/menubar/file | edit | view | go | help -> registerAppAction, menu "tools", the menu's name as a label prefix ("File: ..."; Zinc has
//                              no menu bar: the same mapping menus.ts uses for entries added to menu_FilePopup and friends)
// Every other target (tab menu, notes pane menus, reader menus, item pane menus) is refused (returns false, logs a warning): they have no
// counterpart in Zinc, and notesPane/addStandaloneNote | addItemNote duplicate the entries plugins also put in main/library/addNote.
// Differences from Zotero: separators are dropped; a submenu is one level (a nested one is flattened into its parent's label);
// setEnabled(false) hides the entry (the registries have no disabled state); collection and app entries get no onShowing call
// (their registries have no per-open hook), so setVisible/setEnabled there only apply to the context given to onCommand.
import {
	registerAppAction,
	registerCollectionAction,
	registerItemAction,
	unregisterAppAction,
	unregisterCollectionAction,
	unregisterItemAction,
	type ItemActionContext,
} from "../../registry";
import type { PluginHostServices, ZoteroGlobal } from "../contract";
import { internalsOf } from "./bridge";
import { guard, isObject, l10nText, makeEvent, ownerId, type Registrations } from "./util";

type Target = "item" | "collection" | "tools" | "add";
const TARGETS: Record<string, Target> = {
	"main/library/item": "item",
	"main/library/collection": "collection",
	"main/menubar/tools": "tools",
	"main/library/addNote": "add",
	"main/library/addAttachment": "add",
	"main/menubar/file": "tools",
	"main/menubar/edit": "tools",
	"main/menubar/view": "tools",
	"main/menubar/go": "tools",
	"main/menubar/help": "tools",
};
/** Zinc has one app menu for the whole menu bar: entries of the others say which one they came from */
const MENUBAR_PREFIX: Record<string, string> = {
	"main/menubar/file": "File",
	"main/menubar/edit": "Edit",
	"main/menubar/view": "View",
	"main/menubar/go": "Go",
	"main/menubar/help": "Help",
};

interface Leaf {
	node: Record<string, any>;
	/** label of the parent submenu, when nested */
	parent?: string;
	/** position among the leaves, for a stable id */
	path: string;
}

/** Flatten a menus tree into its menuitems (separators dropped, a submenu's items remember the submenu). */
function leaves(menus: unknown, resolve: (n: Record<string, any>) => string, parent?: string, path = ""): Leaf[] {
	if (!Array.isArray(menus)) return [];
	const out: Leaf[] = [];
	menus.forEach((m, i) => {
		if (!isObject(m) || m.menuType === "separator") return;
		const p = `${path}${i}`;
		if (m.menuType === "submenu") {
			const label = resolve(m);
			out.push(...leaves(m.menus, resolve, parent ? `${parent} / ${label}` : label, `${p}.`));
		} else out.push({ node: m, parent, path: p });
	});
	return out;
}

export function createMenuManager(zotero: ZoteroGlobal, host: PluginHostServices, regs: Registrations) {
	const menus = new Map<string, { undo: () => void }>();

	/** The mutable state a menuitem's onShowing edits through the context's setters. */
	function stateOf(node: Record<string, any>) {
		return {
			visible: true,
			enabled: true,
			l10nID: node.l10nID as string | undefined,
			l10nArgs: node.l10nArgs as Record<string, unknown> | undefined,
			icon: node.icon as string | undefined,
		};
	}

	function register(options: unknown): string | false {
		if (!isObject(options)) return false;
		const { menuID, pluginID, target } = options;
		if (typeof menuID !== "string" || typeof pluginID !== "string" || typeof target !== "string") {
			host.log("warn", "MenuManager.registerMenu: menuID, pluginID and target are required", String(pluginID ?? ""));
			return false;
		}
		const kind = TARGETS[target];
		if (!kind) {
			host.log("warn", `MenuManager.registerMenu: target "${target}" is not supported`, pluginID);
			return false;
		}
		if (menus.has(menuID)) return false;

		const labelOfNode = (n: Record<string, any>, st?: ReturnType<typeof stateOf>) =>
			l10nText(host, st?.l10nID ?? n.l10nID, st?.l10nArgs ?? n.l10nArgs, typeof n.label === "string" ? n.label : (n.l10nID ?? ""));
		const list = leaves(options.menus, (n) => labelOfNode(n));
		const itemIds: string[] = [];
		const collIds: string[] = [];
		const appIds: string[] = [];

		/** The context object passed to onShowing / onCommand. `extra` carries what the target adds (items, collectionTreeRows). */
		const contextFor = (st: ReturnType<typeof stateOf>, extra: Record<string, unknown>) => ({
			menuElem: null,
			tabType: "library",
			...extra,
			setVisible: (v: boolean) => {
				st.visible = !!v;
			},
			setEnabled: (v: boolean) => {
				st.enabled = !!v;
			},
			setL10nID: (id: string) => {
				st.l10nID = id;
			},
			setL10nArgs: (a: unknown) => {
				st.l10nArgs = typeof a === "string" ? (JSON.parse(a) as Record<string, unknown>) : (a as Record<string, unknown>);
			},
			setIcon: (i: string) => {
				st.icon = i;
			},
		});
		const command = (leaf: Leaf, st: ReturnType<typeof stateOf>, extra: Record<string, unknown>) =>
			guard(host, pluginID, `menu ${menuID}.onCommand`, leaf.node.onCommand, makeEvent("command"), contextFor(st, extra));
		const show = (leaf: Leaf, st: ReturnType<typeof stateOf>, extra: Record<string, unknown>) => {
			st.visible = st.enabled = true;
			st.l10nID = leaf.node.l10nID;
			st.l10nArgs = leaf.node.l10nArgs;
			guard(host, pluginID, `menu ${menuID}.onShowing`, leaf.node.onShowing, makeEvent("popupshowing"), contextFor(st, extra));
		};

		for (const leaf of list) {
			const id = `plugin-menu:${menuID}:${leaf.path}`;
			const st = stateOf(leaf.node);
			const bar = MENUBAR_PREFIX[target];
			const fullLabel = () => {
				const own = leaf.parent ? `${leaf.parent}: ${labelOfNode(leaf.node, st)}` : labelOfNode(leaf.node, st);
				return bar ? `${bar}: ${own}` : own;
			};
			if (kind === "item") {
				// the item list's menu: onShowing runs once per menu build (the shell asks visible/label with one context object)
				const shown = new WeakSet<object>();
				const showOnce = (ctx: ItemActionContext) => {
					if (!shown.has(ctx)) {
						shown.add(ctx);
						show(leaf, st, itemExtra(ctx));
					}
				};
				const itemExtra = (ctx: ItemActionContext) => ({ items: itemsFor(zotero, host, ctx), collectionTreeRow: null });
				registerItemAction({
					id,
					group: "maintain",
					icon: undefined,
					// the registry's submenu is a single static label: use the plugin's top-level submenu
					submenu: leaf.parent?.split(" / ")[0],
					label: (ctx) => (showOnce(ctx), labelOfNode(leaf.node, st)),
					visible: (ctx) => (showOnce(ctx), st.visible && st.enabled),
					run: (ctx) => void command(leaf, st, itemExtra(ctx)),
				});
				itemIds.push(id);
			} else if (kind === "collection") {
				registerCollectionAction({
					id,
					label: fullLabel(),
					run: ({ collectionKey, name }) => {
						const row = collectionRow(collectionKey, name, host.ui.libraryId());
						void command(leaf, st, { items: [], collectionTreeRow: row, collectionTreeRows: [row] });
					},
				});
				collIds.push(id);
			} else {
				registerAppAction({
					id,
					label: fullLabel,
					menu: kind,
					when: () => st.visible && st.enabled,
					run: () => void command(leaf, st, { items: [] }),
				});
				appIds.push(id);
			}
		}

		const undo = () => {
			itemIds.forEach(unregisterItemAction);
			collIds.forEach(unregisterCollectionAction);
			appIds.forEach(unregisterAppAction);
		};
		menus.set(menuID, { undo });
		regs.add(ownerId(host, pluginID, options), () => unregister(menuID));
		return menuID;
	}

	function unregister(menuID: string): boolean {
		const m = menus.get(menuID);
		if (!m) return false;
		menus.delete(menuID);
		m.undo();
		return true;
	}

	return { registerMenu: register, unregisterMenu: unregister };
}

/** Zotero.Item objects for the keys of an item menu: the shell's selection. The right-clicked one is built from its list row; the
 *  others come from Zotero.Items.getByLibraryAndKey when that answers synchronously (the layer caches loaded items), else from a bare row. */
function itemsFor(zotero: ZoteroGlobal, host: PluginHostServices, ctx: ItemActionContext): unknown[] {
	const internals = internalsOf(zotero);
	const lib = host.ui.libraryId();
	const getter = isObject(zotero.Items) ? zotero.Items.getByLibraryAndKey : undefined;
	return ctx.keys.map((key) => {
		if (key === ctx.item.key) return internals.itemFromRow(ctx.item);
		try {
			const it = typeof getter === "function" ? getter.call(zotero.Items, lib, key) : null;
			if (isObject(it) && typeof it.then !== "function") return it;
		} catch {
			/* fall through to the bare row */
		}
		return internals.itemFromRow({ key, itemType: "journalArticle", title: "" });
	});
}

/** A CollectionTreeRow stand-in: the collection plus the predicates plugins test. */
function collectionRow(key: string, name: string, libraryID: number) {
	const ref = { key, name, libraryID, id: key, isCollection: () => true };
	return {
		id: `C${key}`,
		ref,
		type: "collection",
		isCollection: () => true,
		isLibrary: () => false,
		isSearch: () => false,
		isGroup: () => false,
		isTrash: () => false,
		isFeed: () => false,
		isDuplicates: () => false,
		isUnfiled: () => false,
		isPublications: () => false,
		isShare: () => false,
		isBucket: () => false,
		visibilityGroup: "default",
	};
}
