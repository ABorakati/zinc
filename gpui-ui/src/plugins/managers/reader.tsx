// Zotero.Reader.registerEventListener / unregisterEventListener over src/reader/plugins.ts (one ReaderPlugin per Zotero plugin).
// Mapped:       renderToolbar          -> ReaderPlugin.toolbar        (handler appends nodes to the toolbar slot)
//               renderTextSelectionPopup -> ReaderPlugin.selectionPopup (params.annotation carries the selected text and page rects)
// Not mapped (no hook in the GPUI reader; the listener is kept but never called, with a one-time warning):
//               renderSidebarAnnotationHeader, renderSidebarAnnotationBody, createAnnotationContextMenu, createColorContextMenu,
//               createThumbnailContextMenu, createSelectorContextMenu, createViewContextMenu, createSelectionPopup (menu variants),
//               renderSidebarAnnotationFooter, handleKeyDown and the rest of Zotero's reader events.
// The handler's `reader` is a small stand-in (type, tabID, itemKey, attachmentKey, and _item / itemID when Zotero.Items answers
// synchronously); `doc` is a plugin DOM document, not the reader's iframe document.
import { createEffect, type JSX } from "solid-js";
import { registerReaderPlugin, unregisterReaderPlugin, type ReaderContext, type ReaderPlugin } from "../../reader/plugins";
import type { PluginElement, PluginHostServices, ZoteroGlobal } from "../contract";
import { domLayer } from "./bridge";
import { guard, isObject, ownerId, type Registrations } from "./util";

export const SUPPORTED_READER_EVENTS = ["renderToolbar", "renderTextSelectionPopup"] as const;
type Handler = (event: Record<string, unknown>) => unknown;
interface Listener {
	type: string;
	handler: Handler;
	pluginId: string;
}

export function createReaderEvents(zotero: ZoteroGlobal, host: PluginHostServices, regs: Registrations) {
	const listeners = new Set<Listener>();
	const warned = new Set<string>();

	const readerFor = (ctx: ReaderContext) => {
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
		return {
			type: "pdf",
			tabID: ctx.attachmentKey,
			_instanceID: ctx.attachmentKey,
			itemKey: ctx.itemKey,
			attachmentKey: ctx.attachmentKey,
			get _item() {
				return lookup();
			},
			get itemID() {
				return lookup()?.id;
			},
			_iframeWindow: null,
		};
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
					params: p,
					append: (...nodes: Parameters<PluginElement["append"]>) => root.append(...nodes),
				});
			}
		});
		return dom.renderPluginDom(root);
	}

	const pluginKey = (pluginId: string) => `zotero-plugin:${pluginId}`;
	/** Re-publish the ReaderPlugin of a Zotero plugin from the listeners it has now. */
	function publish(pluginId: string) {
		const has = (type: string) => [...listeners].some((l) => l.pluginId === pluginId && l.type === type);
		const toolbar = has("renderToolbar");
		const popup = has("renderTextSelectionPopup");
		if (!toolbar && !popup) return unregisterReaderPlugin(pluginKey(pluginId));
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

	return { registerEventListener: register, unregisterEventListener: unregister, listeners: () => [...listeners] };
}
