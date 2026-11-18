// Zotero.Reader.registerEventListener / unregisterEventListener over src/reader/plugins.ts (one ReaderPlugin per Zotero plugin).
// Mapped:       renderToolbar          -> ReaderPlugin.toolbar        (handler appends nodes to the toolbar slot)
//               renderTextSelectionPopup -> ReaderPlugin.selectionPopup (params.annotation carries the selected text and page rects)
//               renderSidebarAnnotationHeader -> ReaderPlugin.annotationHeader (nodes drawn in the annotation card's header row;
//                                              params.annotation is the annotation's JSON, as Zotero's reader passes it)
//               createAnnotationContextMenu -> ReaderPlugin.annotationMenu (append({label, onCommand, disabled, checked, color, groups})
//                                              adds items at the end of the annotation menu; params.ids are the annotation ids)
//               createViewContextMenu  -> ReaderPlugin.viewMenu       (items at the end of the toolbar's View menu; Zinc's reader has no
//                                              right-click menu on the page itself)
//               createThumbnailContextMenu -> ReaderPlugin.thumbnailMenu (params.ids / params.pageIndexes: the 0-based pages)
// Not mapped (no hook in the GPUI reader; the listener is kept but never called, with a one-time warning):
//               renderSidebarAnnotationBody / Footer, createColorContextMenu, createSelectorContextMenu, createSelectionPopup (menu variants),
//               handleKeyDown and the rest of Zotero's reader events.
// The handler's `reader` is a small stand-in (type, tabID, itemKey, attachmentKey, and _item / itemID when Zotero.Items answers
// synchronously, _internalReader.getSelectedAnnotations); `doc` is a plugin DOM document, not the reader's iframe document.
// Zotero.Reader._readers and getByTabID list Zinc's open readers (src/reader/plugins.ts openReaders).
import { createEffect, type JSX } from "solid-js";
import { sessionOf } from "../../reader/annotations/session";
import { openReaders, registerReaderPlugin, unregisterReaderPlugin, type ReaderContext, type ReaderPlugin } from "../../reader/plugins";
import type { MenuItem } from "../../ui/core";
import type { PluginElement, PluginHostServices, ZoteroGlobal } from "../contract";
import { domLayer } from "./bridge";
import { guard, isObject, ownerId, type Registrations } from "./util";

export const SUPPORTED_READER_EVENTS = [
	"renderToolbar",
	"renderTextSelectionPopup",
	"renderSidebarAnnotationHeader",
	"createAnnotationContextMenu",
	"createViewContextMenu",
	"createThumbnailContextMenu",
] as const;
type Handler = (event: Record<string, unknown>) => unknown;
interface Listener {
	type: string;
	handler: Handler;
	pluginId: string;
}

/** A menu item as plugins append it (Zotero's `_openContextMenu` shape) -> Zinc's MenuItem. */
export function toMenuItem(raw: unknown): MenuItem {
	const o = isObject(raw) ? raw : {};
	const m: MenuItem = { label: String(o.label ?? "") };
	if (o.disabled) m.disabled = true;
	if (o.checked) m.checked = true;
	if (typeof o.color === "string") {
		m.icon = "circle";
		m.iconColor = o.color;
	}
	if (Array.isArray(o.groups) && o.groups.length) m.submenu = o.groups.map(toMenuItem);
	else if (typeof o.onCommand === "function") {
		const fn = o.onCommand as () => unknown;
		m.onSelect = () => {
			try {
				const r = fn();
				if (r && typeof (r as Promise<unknown>).then === "function") (r as Promise<unknown>).catch((e) => console.error(e));
			} catch (e) {
				console.error("[reader] menu command:", e);
			}
		};
	}
	return m;
}

export function createReaderEvents(zotero: ZoteroGlobal, host: PluginHostServices, regs: Registrations) {
	const listeners = new Set<Listener>();
	const warned = new Set<string>();
	const readers = new WeakMap<ReaderContext, Record<string, unknown>>();

	const readerFor = (ctx: ReaderContext): Record<string, unknown> => {
		const known = readers.get(ctx);
		if (known) return known;
		const lookup = () => {
			const items = zotero.Items;
			try {
				const it =
					isObject(items) && typeof items.getByLibraryAndKey === "function"
						? items.getByLibraryAndKey(host.ui.libraryId(), ctx.attachmentKey)
						: null;
				return isObject(it) && typeof it.then !== "function" ? it : null;
			} catch {
				return null;
			}
		};
		const annotations = () => sessionOf(ctx.attachmentKey)?.store.list() ?? [];
		const selected = () => {
			const id = sessionOf(ctx.attachmentKey)?.ui.selectedId();
			return id ? annotations().filter((a) => a.id === id) : [];
		};
		const r = {
			type: "pdf",
			tabID: ctx.attachmentKey,
			_instanceID: ctx.attachmentKey,
			itemKey: ctx.itemKey,
			attachmentKey: ctx.attachmentKey,
			get _item() {
				const it = lookup();
				// plugins ask the open item how many annotations it has (Zotero's Item.numAnnotations)
				return it && typeof it.numAnnotations !== "function"
					? new Proxy(it, {
							get: (t, k) => {
								if (k === "numAnnotations") return () => annotations().length;
								const v = Reflect.get(t, k, t);
								return typeof v === "function" ? v.bind(t) : v;
							},
						})
					: it;
			},
			get itemID() {
				return lookup()?.id;
			},
			get annotationItemIDs() {
				return [];
			},
			_iframeWindow: null,
			_window: null,
			_title: "",
			_internalReader: {
				getSelectedAnnotations: () => selected(),
				get _state() {
					return { annotations: annotations(), selectedAnnotationIDs: selected().map((a) => a.id) };
				},
			},
			getSelectedAnnotations: () => selected(),
			focus() {},
		};
		readers.set(ctx, r);
		return r;
	};

	/** The element a render* event fills: handlers append into it, the reader draws it. Re-runs the handlers when `params` changes. */
	function slot(pluginId: string, type: string, ctx: ReaderContext, params: () => Record<string, unknown>): JSX.Element {
		const dom = domLayer();
		if (!dom) return <></>;
		const doc = dom.createPluginDocument({ kind: "html", l10n: host.l10n });
		const root: PluginElement = doc.createElement("div");
		root.style.display = "flex";
		root.style.alignItems = "center";
		const reader = readerFor(ctx);
		createEffect(() => {
			const p = params();
			root.innerHTML = "";
			for (const l of listeners) {
				if (l.type !== type || l.pluginId !== pluginId) continue;
				guard(host, pluginId, `reader ${type}`, l.handler, {
					reader,
					doc,
					type,
					params: p,
					append: (...nodes: Parameters<PluginElement["append"]>) => root.append(...nodes),
				});
			}
		});
		return dom.renderPluginDom(root);
	}

	/** The items a plugin's create*ContextMenu handlers append for one opening of a menu. */
	function menu(pluginId: string, type: string, ctx: ReaderContext, params: Record<string, unknown>): MenuItem[] {
		const out: MenuItem[] = [];
		const dom = domLayer();
		const doc = dom ? dom.createPluginDocument({ kind: "html", l10n: host.l10n }) : undefined;
		const reader = readerFor(ctx);
		for (const l of [...listeners]) {
			if (l.type !== type || l.pluginId !== pluginId) continue;
			guard(host, pluginId, `reader ${type}`, l.handler, {
				reader,
				doc,
				type,
				params,
				append: (...items: unknown[]) => {
					for (const i of items) out.push(toMenuItem(i));
				},
			});
		}
		return out;
	}

	const pluginKey = (pluginId: string) => `zotero-plugin:${pluginId}`;
	/** Re-publish the ReaderPlugin of a Zotero plugin from the listeners it has now. */
	function publish(pluginId: string) {
		const has = (type: string) => [...listeners].some((l) => l.pluginId === pluginId && l.type === type);
		const toolbar = has("renderToolbar");
		const popup = has("renderTextSelectionPopup");
		const header = has("renderSidebarAnnotationHeader");
		const annMenu = has("createAnnotationContextMenu");
		const viewMenu = has("createViewContextMenu");
		const thumbMenu = has("createThumbnailContextMenu");
		if (!toolbar && !popup && !header && !annMenu && !viewMenu && !thumbMenu) return unregisterReaderPlugin(pluginKey(pluginId));
		const plugin: ReaderPlugin = { id: pluginKey(pluginId) };
		if (toolbar) plugin.toolbar = (ctx) => slot(pluginId, "renderToolbar", ctx, () => ({}));
		if (popup)
			plugin.selectionPopup = (ctx) =>
				slot(pluginId, "renderTextSelectionPopup", ctx, () => {
					const s = ctx.selection();
					return {
						annotation: s ? { type: "highlight", text: s.text, position: { pageIndex: s.page, rects: s.rects } } : null,
						ids: [],
					};
				});
		if (header) plugin.annotationHeader = (ctx, a) => slot(pluginId, "renderSidebarAnnotationHeader", ctx, () => ({ annotation: a() }));
		if (annMenu)
			plugin.annotationMenu = (ctx, e) =>
				menu(pluginId, "createAnnotationContextMenu", ctx, { ids: e.ids, currentID: e.ids[0], x: 0, y: 0 });
		if (viewMenu) plugin.viewMenu = (ctx) => menu(pluginId, "createViewContextMenu", ctx, { x: 0, y: 0 });
		if (thumbMenu)
			plugin.thumbnailMenu = (ctx, pages) =>
				menu(pluginId, "createThumbnailContextMenu", ctx, { ids: pages, pageIndexes: pages, x: 0, y: 0 });
		registerReaderPlugin(plugin);
	}

	function register(type: unknown, handler: unknown, pluginID: unknown): void {
		if (typeof type !== "string" || typeof handler !== "function") return;
		const pluginId = ownerId(host, typeof pluginID === "string" && pluginID ? pluginID : "unknown", handler);
		if (!(SUPPORTED_READER_EVENTS as readonly string[]).includes(type) && !warned.has(`${pluginId}:${type}`)) {
			warned.add(`${pluginId}:${type}`);
			host.log("warn", `Reader.registerEventListener: "${type}" has no counterpart in Zinc's reader and is never called`, pluginId);
		}
		const l: Listener = { type, handler: handler as Handler, pluginId };
		listeners.add(l);
		regs.add(pluginId, () => {
			listeners.delete(l);
			publish(pluginId);
		});
		publish(pluginId);
	}

	function unregister(type: unknown, handler: unknown): void {
		for (const l of [...listeners]) {
			if (l.type === type && l.handler === handler) {
				listeners.delete(l);
				publish(l.pluginId);
			}
		}
	}

	/** Zotero.Reader's view of Zinc's open readers: `_readers` (the stand-ins, oldest first) and getByTabID. */
	const open = () => openReaders().map(readerFor);
	const getByTabID = (tabID: unknown) => open().find((r) => r.tabID === tabID);

	return { registerEventListener: register, unregisterEventListener: unregister, listeners: () => [...listeners], open, getByTabID };
}
