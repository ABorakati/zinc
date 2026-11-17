// Menu entries plugins put straight into the main window's DOM (make-it-red's <menuitem> in menu_viewPopup, zotero-plugin-toolkit's
// ztoolkit.Menu.register into zotero-itemmenu) turned into Zinc registry actions. The DOM layer only records them (dom/document.ts
// mainWindowAnchors); this keeps the registry in step with every change under a menu anchor.
//   zotero-itemmenu            -> item actions (the list's right-click menu); "popupshowing" is fired once per menu build
//   zotero-collectionmenu      -> collection actions
//   menu_ToolsPopup, menu_viewPopup, menu_FilePopup, menu_EditPopup, menu_HelpPopup -> app actions in the Tools menu (Zinc has no
//                                 View/File/Edit/Help menus; entries from those carry the menu's name as a prefix)
// Not mapped: toolbar buttons, separators, icons, key attributes, oncommand="..." strings (there is no script evaluation outside the
// sandbox), nested submenus beyond one level (flattened into "A / B"), disabled entries (hidden instead).
import {
	registerAppAction,
	registerCollectionAction,
	registerItemAction,
	unregisterAppAction,
	unregisterCollectionAction,
	unregisterItemAction,
	type ItemActionContext,
} from "../registry";
import type { PluginDocument, PluginElement, PluginHostServices, PluginNode } from "./contract";
import { mainWindowAnchors } from "./dom/index";

type Kind = "item" | "collection" | "tools";
const TARGETS: Record<string, Kind> = {
	"zotero-itemmenu": "item",
	"zotero-collectionmenu": "collection",
	menu_ToolsPopup: "tools",
	menu_viewPopup: "tools",
	menu_FilePopup: "tools",
	menu_EditPopup: "tools",
	menu_HelpPopup: "tools",
};
const MENU_NAME: Record<string, string> = {
	menu_viewPopup: "View",
	menu_FilePopup: "File",
	menu_EditPopup: "Edit",
	menu_HelpPopup: "Help",
};

interface Leaf {
	el: PluginElement;
	/** label path of the enclosing <menu> elements */
	submenu?: string;
}

const isTrue = (v: string | null) => v !== null && v !== "false";

export function bridgeWindowMenus(doc: PluginDocument, host: PluginHostServices): () => void {
	const anchors = mainWindowAnchors(doc);
	if (!anchors) return () => {};
	const registered = new Map<string, { kind: Kind; id: string }[]>();

	const labelOf = (el: PluginElement): string => {
		const attr = el.getAttribute("label");
		if (attr) return attr;
		const l10nId = el.getAttribute("data-l10n-id");
		if (l10nId) {
			let args: Record<string, unknown> | undefined;
			try {
				args = JSON.parse(el.getAttribute("data-l10n-args") ?? "null") ?? undefined;
			} catch {
				args = undefined;
			}
			const m = host.l10n.format(l10nId, args);
			const text = m?.attributes.label ?? m?.value;
			if (text) return text;
		}
		return el.textContent?.trim() || el.id || "Plugin entry";
	};
	const shown = (el: PluginElement) => !isTrue(el.getAttribute("hidden")) && !isTrue(el.getAttribute("disabled"));

	function leaves(nodes: PluginElement[], submenu?: string): Leaf[] {
		const out: Leaf[] = [];
		for (const n of nodes) {
			const tag = n.localName;
			if (tag === "menuitem") out.push({ el: n, submenu });
			else if (tag === "menu") {
				const popup = n.children.find((c) => c.localName === "menupopup");
				const label = labelOf(n);
				if (popup) out.push(...leaves(popup.children, submenu ? `${submenu} / ${label}` : label));
			}
		}
		return out;
	}

	const event = (type: string) => {
		const E = doc.defaultView?.Event as (new (t: string, i?: object) => unknown) | undefined;
		return (E ? new E(type, { bubbles: false }) : { type }) as Parameters<PluginNode["dispatchEvent"]>[0];
	};
	const guard = (what: string, fn: () => void) => {
		try {
			fn();
		} catch (e) {
			host.log("error", `${what}: ${e instanceof Error ? e.message : String(e)}`);
		}
	};
	const run = (el: PluginElement) => guard(`menu entry "${labelOf(el)}"`, () => (el as unknown as { click(): void }).click());

	function rebuild(anchorId: string): void {
		const kind = TARGETS[anchorId];
		if (!kind) return;
		for (const r of registered.get(anchorId) ?? [])
			(r.kind === "item" ? unregisterItemAction : r.kind === "collection" ? unregisterCollectionAction : unregisterAppAction)(r.id);
		const popup = doc.getElementById(anchorId);
		const list = leaves(anchors!.injections(anchorId));
		const ids: { kind: Kind; id: string }[] = [];
		// the item menu's "popupshowing" handlers decide visibility from the selection: fire it once per menu build (one context object)
		const shownFor = new WeakSet<object>();
		const showing = (ctx: object) => {
			if (shownFor.has(ctx) || !popup) return;
			shownFor.add(ctx);
			guard("zotero-itemmenu popupshowing", () => popup.dispatchEvent(event("popupshowing")));
		};
		list.forEach((leaf, i) => {
			const id = `plugin-dom:${anchorId}:${i}`;
			const prefix = MENU_NAME[anchorId];
			const fullLabel = () => [prefix, leaf.submenu, labelOf(leaf.el)].filter((x): x is string => !!x).join(": ");
			if (kind === "item") {
				registerItemAction({
					id,
					group: "maintain",
					submenu: leaf.submenu?.split(" / ")[0],
					label: (ctx: ItemActionContext) => (showing(ctx), labelOf(leaf.el)),
					visible: (ctx: ItemActionContext) => (showing(ctx), shown(leaf.el)),
					run: () => run(leaf.el),
				});
			} else if (kind === "collection") {
				registerCollectionAction({ id, label: fullLabel(), run: () => run(leaf.el) });
			} else {
				registerAppAction({ id, label: fullLabel, menu: "tools", when: () => shown(leaf.el), run: () => run(leaf.el) });
			}
			ids.push({ kind, id });
		});
		registered.set(anchorId, ids);
	}

	/** the menu anchor a node sits under, if any */
	const anchorOf = (n: PluginNode | null): string | null => {
		for (let p = n; p; p = p.parentNode) {
			const id = (p as PluginElement).id;
			if (id && TARGETS[id] && anchors!.has(id)) return id;
		}
		return null;
	};
	// changes come in bursts (a plugin builds a submenu item by item): rebuild each touched anchor once, after the burst
	const dirty = new Set<string>();
	let queued = false;
	const off = doc.onMutation((target) => {
		const a = anchorOf(target);
		if (!a) return;
		dirty.add(a);
		if (queued) return;
		queued = true;
		queueMicrotask(() => {
			queued = false;
			for (const id of [...dirty]) rebuild(id);
			dirty.clear();
		});
	});
	for (const id of Object.keys(TARGETS)) if (anchors.injections(id).length) rebuild(id);

	return () => {
		off();
		for (const id of [...registered.keys()]) {
			for (const r of registered.get(id) ?? [])
				(r.kind === "item" ? unregisterItemAction : r.kind === "collection" ? unregisterCollectionAction : unregisterAppAction)(
					r.id,
				);
		}
		registered.clear();
	};
}
